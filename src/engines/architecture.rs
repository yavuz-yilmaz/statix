use std::fs;
use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;

use crate::engines::Context;
use crate::model::{Diagnostic, EngineName, EngineResult, Language, Severity};

const ENGINE: EngineName = EngineName::Architecture;

#[derive(Default, Deserialize)]
struct RulesFile {
    #[serde(default)]
    rules: Vec<Rule>,
}

#[derive(Deserialize)]
struct Rule {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(rename = "match")]
    matches: Option<String>,
    from: Option<String>,
    forbid: Option<String>,
    pattern: Option<String>,
    #[serde(rename = "where")]
    applies_to: Option<String>,
    severity: Option<String>,
}

struct CompiledRule {
    name: String,
    severity: Severity,
    kind: RuleKind,
}

enum RuleKind {
    ForbidImport(String),
    FromPath {
        from: String,
        from_glob: Regex,
        forbidden: String,
        forbidden_glob: Regex,
        forbidden_fragment: String,
    },
    RequirePattern {
        location: String,
        location_glob: Regex,
        pattern: String,
    },
}

impl CompiledRule {
    fn new(raw: Rule) -> Option<Self> {
        let kind = match raw.kind.as_str() {
            "forbid_import" => RuleKind::ForbidImport(nonempty(raw.matches)?),
            "forbid_import_from_path" => {
                let from = nonempty(raw.from)?;
                let forbidden = nonempty(raw.forbid)?;
                RuleKind::FromPath {
                    from_glob: compile_glob(&from)?,
                    forbidden_glob: compile_glob(&forbidden)?,
                    forbidden_fragment: forbidden.replace("**", ""),
                    from,
                    forbidden,
                }
            }
            "require_pattern" => {
                let location = nonempty(raw.applies_to)?;
                RuleKind::RequirePattern {
                    location_glob: compile_glob(&location)?,
                    location,
                    pattern: nonempty(raw.pattern)?,
                }
            }
            _ => return None,
        };
        let severity = match raw.severity.as_deref() {
            Some("error") => Severity::Error,
            Some("info") => Severity::Info,
            _ => Severity::Warning,
        };
        Some(Self {
            name: raw.name,
            severity,
            kind,
        })
    }

    fn emit(
        &self,
        path: &str,
        line: usize,
        message: String,
        help: impl Into<String>,
    ) -> Diagnostic {
        let mut diagnostic = Diagnostic::new(
            ENGINE,
            format!("arch/{}", self.name),
            self.severity,
            path,
            line,
            0,
            message,
            help,
        );
        diagnostic.category = "Architecture".into();
        diagnostic
    }

    fn check(&self, path: &str, text: &str, imports: &[&str], out: &mut Vec<Diagnostic>) {
        match &self.kind {
            RuleKind::ForbidImport(forbidden) => {
                for import in imports.iter().filter(|import| import.contains(forbidden)) {
                    out.push(self.emit(
                        path,
                        first_line_containing(text, import),
                        format!("Forbidden import '{import}' (rule: {})", self.name),
                        "This import is not allowed by your architecture rules",
                    ));
                }
            }
            RuleKind::FromPath {
                from,
                from_glob,
                forbidden,
                forbidden_glob,
                forbidden_fragment,
            } if from_glob.is_match(path) => {
                for import in imports.iter().filter(|import| {
                    forbidden_glob.is_match(import) || import.contains(forbidden_fragment)
                }) {
                    out.push(self.emit(
                        path,
                        first_line_containing(text, import),
                        format!(
                            "Import '{import}' is forbidden from '{from}' (rule: {})",
                            self.name
                        ),
                        format!("Files in '{from}' cannot import from '{forbidden}'"),
                    ));
                }
            }
            RuleKind::RequirePattern {
                location,
                location_glob,
                pattern,
            } if location_glob.is_match(path) && !text.contains(pattern) => {
                out.push(self.emit(
                    path,
                    0,
                    format!(
                        "Required pattern '{pattern}' not found (rule: {})",
                        self.name
                    ),
                    format!("Files matching '{location}' must contain '{pattern}'"),
                ));
            }
            _ => {}
        }
    }
}

fn first_line_containing(text: &str, fragment: &str) -> usize {
    text.lines()
        .position(|line| line.contains(fragment))
        .map_or(0, |line| line + 1)
}

fn nonempty(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.is_empty())
}

fn compile_glob(glob: &str) -> Option<Regex> {
    let mut expression = String::from("^");
    let mut chars = glob.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '*' if chars.next_if_eq(&'*').is_some() => {
                expression.push_str(".*");
                chars.next_if_eq(&'/');
            }
            '*' => expression.push_str("[^/]*"),
            '?' => expression.push_str("[^/]"),
            '[' if chars.clone().any(|next| next == ']') => {
                expression.push('[');
                for next in chars.by_ref() {
                    expression.push(next);
                    if next == ']' {
                        break;
                    }
                }
            }
            literal => expression.push_str(&regex::escape(&literal.to_string())),
        }
    }
    expression.push('$');
    Regex::new(&expression).ok()
}

static JS_IMPORT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?:import|from)\s+["']([^"']+)["']"#).unwrap());
static JS_REQUIRE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"require\s*\(\s*["']([^"']+)["']\s*\)"#).unwrap());
static PY_IMPORT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:from|import)\s+([\w.]+)").unwrap());
static GO_IMPORT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?m)^\s*import\s+"([^"]+)""#).unwrap());
static GO_BLOCK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)import\s*\(([^)]*)\)").unwrap());
static GO_PATH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""([^"]+)""#).unwrap());

fn capture_imports<'a>(regex: &Regex, content: &'a str) -> impl Iterator<Item = &'a str> {
    regex
        .captures_iter(content)
        .filter_map(|capture| capture.get(1))
        .map(|item| item.as_str())
}

fn extract_imports(content: &str, language: Language) -> Vec<&str> {
    match language {
        Language::TypeScript | Language::JavaScript => capture_imports(&JS_IMPORT, content)
            .chain(capture_imports(&JS_REQUIRE, content))
            .collect(),
        Language::Python => capture_imports(&PY_IMPORT, content).collect(),
        Language::Go => capture_imports(&GO_IMPORT, content)
            .chain(
                capture_imports(&GO_BLOCK, content)
                    .flat_map(|block| capture_imports(&GO_PATH, block)),
            )
            .collect(),
        _ => Vec::new(),
    }
}

fn skipped(reason: &str) -> EngineResult {
    let mut result = EngineResult::new(ENGINE, Vec::new());
    result.skipped = true;
    result.skip_reason = Some(reason.into());
    result
}

pub fn run(context: &Context<'_>) -> EngineResult {
    let Some(directory) = context.config.config_dir.as_ref() else {
        return skipped("No architecture rules configured");
    };
    let rules_path = crate::config::yaml_file(directory, "rules");
    let data = fs::read_to_string(rules_path).ok();
    let raw = data.and_then(|data| serde_yaml::from_str::<RulesFile>(&data).ok());
    let rules = raw
        .into_iter()
        .flat_map(|file| file.rules)
        .filter_map(CompiledRule::new)
        .collect::<Vec<_>>();
    if rules.is_empty() {
        return skipped("No rules found in rules file");
    }
    let mut diagnostics = Vec::new();
    for file in context.files {
        let imports = extract_imports(&file.text, file.language);
        for rule in &rules {
            rule.check(&file.path, &file.text, &imports, &mut diagnostics);
        }
    }
    EngineResult::new(ENGINE, diagnostics)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_rules_match_nested_paths_and_report_locations() {
        let yaml = r#"
name: no-database
type: forbid_import_from_path
from: src/api/**/*.ts
forbid: "**/db/**"
severity: error
"#;
        let rule = CompiledRule::new(serde_yaml::from_str(yaml).unwrap()).unwrap();
        let text = "\nimport { store } from '../db/store';\n";
        let mut diagnostics = Vec::new();
        rule.check(
            "src/api/v1/items.ts",
            text,
            &extract_imports(text, Language::TypeScript),
            &mut diagnostics,
        );
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].line, 2);
        assert_eq!(diagnostics[0].rule, "arch/no-database");
    }

    #[test]
    fn extracts_aliased_and_standalone_go_imports() {
        let source = "import \"fmt\"\nimport (\n alias \"example.org/test\"\n)";
        assert_eq!(
            extract_imports(source, Language::Go),
            ["fmt", "example.org/test"]
        );
    }
}
