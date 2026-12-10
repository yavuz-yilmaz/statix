use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use globset::Glob;
use regex::Regex;
use serde_json::{Value, json};

use super::javascript_context::Environment;
use super::lint;
use crate::engines::Context;
use crate::engines::tools::{
    Tool, batches, command_target, field, is_generated, numeric, path_relative,
};
use crate::model::{Diagnostic, Language, Severity};

const JS: &[Language] = &[Language::TypeScript, Language::JavaScript];
const TIMEOUT: Duration = Duration::from_secs(120);
static OX_MESSAGE_PATH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)\S+\.\w+:\d+:\d+.*$").unwrap());
static UNUSED_UNDERSCORE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?:Variable|Parameter|Catch parameter) '_[^']*' (?:is declared but never used|is caught but never used)",
).unwrap()
});
static VITE_QUERY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"["'][^"']*\?(?:worker|sharedworker|worker-url|url|raw|inline|init)\b"#).unwrap()
});
static TSC_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(.+?)\((\d+),(\d+)\):\s+(error|warning)\s+TS(\d+):\s+(.+)$").unwrap()
});

fn package_json(root: &Path) -> Value {
    fs::read(root.join("package.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn package_has(package: &Value, dependency: &str) -> bool {
    [
        "dependencies",
        "devDependencies",
        "peerDependencies",
        "optionalDependencies",
    ]
    .iter()
    .any(|key| package[key].get(dependency).is_some())
}

fn find_framework(root: &Path, package: &Value) -> &'static str {
    if package_has(package, "next") {
        "nextjs"
    } else if package_has(package, "@remix-run/react") || package_has(package, "@remix-run/dev") {
        "remix"
    } else if package_has(package, "expo") {
        "expo"
    } else if package_has(package, "astro") {
        "astro"
    } else if package_has(package, "vite")
        || ["vite.config.js", "vite.config.ts", "vite.config.mjs"]
            .iter()
            .any(|path| root.join(path).is_file())
    {
        "vite"
    } else if package_has(package, "react") {
        "react"
    } else {
        ""
    }
}

fn test_globals_for(root: &Path, package: &Value) -> Vec<&'static str> {
    let common = [
        "describe",
        "it",
        "expect",
        "test",
        "beforeAll",
        "afterAll",
        "beforeEach",
        "afterEach",
    ];
    if package_has(package, "vitest") {
        return common.into_iter().chain(["vi"]).collect();
    }
    if ["jest", "ts-jest", "@jest/core"]
        .iter()
        .any(|name| package_has(package, name))
    {
        return common.into_iter().chain(["jest"]).collect();
    }
    if package_has(package, "mocha") {
        return vec![
            "describe",
            "it",
            "before",
            "after",
            "beforeEach",
            "afterEach",
        ];
    }
    if ["jest.config.js", "jest.config.ts", "jest.config.mjs"]
        .iter()
        .any(|name| root.join(name).is_file())
    {
        return common.into_iter().chain(["jest"]).collect();
    }
    if ["vitest.config.ts", "vitest.config.js"]
        .iter()
        .any(|name| root.join(name).is_file())
    {
        return common.into_iter().chain(["vi"]).collect();
    }
    if root.join(".mocharc.yml").is_file() {
        return vec![
            "describe",
            "it",
            "before",
            "after",
            "beforeEach",
            "afterEach",
        ];
    }
    Vec::new()
}

fn config(context: &Context<'_>, environment: &Environment) -> Value {
    let package = package_json(context.root);
    let framework = find_framework(context.root, &package);
    let mut plugins = vec!["import", "unicorn", "typescript"];
    let mut rules = json!({
        "no-unused-vars": ["warn", {"ignoreUsingDeclarations": true, "varsIgnorePattern": "^_", "argsIgnorePattern": "^_."}],
        "no-undef": if context.files.iter().any(|file| file.language == Language::Php) { "warn" } else { "error" },
        "no-constant-condition": "warn",
        "no-control-regex": "off",
        "no-debugger": "warn",
        "no-empty": "warn",
        "no-extra-boolean-cast": "warn",
        "no-irregular-whitespace": "warn",
        "no-loss-of-precision": "error",
        "import/no-duplicates": "warn",
        "unicorn/no-unnecessary-await": "warn"
    });
    let react = matches!(framework, "react" | "nextjs" | "vite" | "remix");
    if react {
        plugins.extend(["react", "react-hooks", "jsx-a11y"]);
        rules["react/no-direct-mutation-state"] = json!("error");
        rules["react-hooks/rules-of-hooks"] = json!("error");
        rules["react-hooks/exhaustive-deps"] = json!("warn");
    }
    if framework == "nextjs" {
        plugins.push("nextjs");
    }

    let mut globals: BTreeMap<String, &str> = test_globals_for(context.root, &package)
        .into_iter()
        .chain([
            "__DEV__",
            "__TEST__",
            "__BROWSER__",
            "__NODE__",
            "__GLOBAL__",
            "__SSR__",
            "__ESM_BROWSER__",
            "__ESM_BUNDLER__",
            "__VERSION__",
            "__COMMIT__",
            "__BUILD__",
        ])
        .map(|name| (name.into(), "readonly"))
        .collect();
    globals.extend(
        environment
            .globals
            .iter()
            .map(|name| (name.clone(), "readonly")),
    );
    if framework == "astro" {
        globals.insert("Astro".into(), "readonly");
        rules["no-undef"] = json!("off");
        rules["no-unused-expressions"] = json!("off");
    }
    json!({
        "plugins": plugins, "rules": rules, "env": {"browser": true, "node": true, "es2022": true},
        "globals": globals, "settings": {}
    })
}

fn local_ignores(patterns: &[String]) -> Vec<globset::GlobMatcher> {
    patterns
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty() && !line.starts_with(['#', '!']))
        .filter_map(|line| {
            let line = line.trim_start_matches('/');
            let pattern = if let Some(prefix) = line.strip_suffix("/*") {
                format!("{prefix}/**")
            } else if !line.contains('*') && Path::new(line).extension().is_none() {
                format!("{line}/**")
            } else {
                line.into()
            };
            Glob::new(&pattern).ok().map(|glob| glob.compile_matcher())
        })
        .collect()
}

fn rule_code(code: &str) -> (&str, &str) {
    if let Some((plugin, rule)) = code.split_once('(')
        && let Some(rule) = rule.strip_suffix(')')
    {
        return (
            plugin.strip_prefix("eslint-plugin-").unwrap_or(plugin),
            rule,
        );
    }
    (
        "eslint",
        if code.is_empty() {
            "syntax-error"
        } else {
            code
        },
    )
}

fn oxlint_findings(
    root: &Path,
    report: &Value,
    seen: &mut HashSet<(String, usize, String, String)>,
) -> io::Result<Vec<Diagnostic>> {
    let diagnostics = report["diagnostics"]
        .as_array()
        .ok_or_else(|| io::Error::other("oxlint report is missing diagnostics"))?;
    Ok(diagnostics
        .iter()
        .filter_map(|entry| {
            let path = path_relative(root, entry["filename"].as_str()?)?;
            let (plugin, code) = rule_code(field(entry, "code", ""));
            let rule = format!("{plugin}/{code}");
            let raw_message = field(entry, "message", "");
            let message = OX_MESSAGE_PATH.replace(raw_message, "");
            let message = if message.trim().is_empty() {
                raw_message
            } else {
                message.trim()
            };
            let span = &entry["labels"][0]["span"];
            let line = numeric(span, "line");
            if (plugin == "import" && VITE_QUERY.is_match(message))
                || (rule == "eslint/no-unused-vars" && UNUSED_UNDERSCORE.is_match(message))
                || (rule == "typescript-eslint/triple-slash-reference"
                    && (path.ends_with(".d.ts") || path.ends_with("sst.config.ts")))
                || !seen.insert((path.clone(), line, rule.clone(), message.to_owned()))
            {
                return None;
            }
            let category = match plugin {
                "react" => "React",
                "import" => "Imports",
                _ => "Lint",
            };
            Some(lint(
                rule,
                super::severity(field(entry, "severity", "")),
                path,
                line,
                numeric(span, "column"),
                message,
                field(entry, "help", ""),
                category,
                false,
            ))
        })
        .collect())
}

pub(super) fn oxlint(context: &Context<'_>, tool: &Tool) -> io::Result<Vec<Diagnostic>> {
    let environment = Environment::load(context);
    let ignores = local_ignores(&environment.ignores);
    let paths: Vec<_> = context
        .files
        .iter()
        .filter(|file| JS.contains(&file.language))
        .filter(|file| {
            !is_generated(file) && !ignores.iter().any(|pattern| pattern.is_match(&file.path))
        })
        .map(|file| command_target(&file.path))
        .collect();
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let mut settings = tempfile::Builder::new()
        .prefix("slopdetector-oxlint-")
        .suffix(".json")
        .tempfile()?;
    serde_json::to_writer(settings.as_file_mut(), &config(context, &environment))?;
    settings.as_file_mut().flush()?;
    let settings_path = settings.path().to_string_lossy();
    let mut prefix = vec!["-c", &settings_path, "--format", "json"];
    let ts = context
        .files
        .iter()
        .any(|file| file.language == Language::TypeScript);
    if ts && context.root.join("tsconfig.json").is_file() {
        prefix.extend(["--tsconfig", "./tsconfig.json"]);
    }
    let mut seen = HashSet::new();
    let mut findings = Vec::new();
    for batch in batches(&paths) {
        let report = tool.run(
            context.root,
            prefix
                .iter()
                .copied()
                .chain(batch.iter().map(String::as_str)),
            TIMEOUT,
        )?;
        let parsed = report.json().ok_or_else(|| {
            let details = report.stderr.lines().take(2).collect::<Vec<_>>().join(" ");
            io::Error::other(format!(
                "oxlint did not return JSON{separator}{details}",
                separator = if details.is_empty() { "" } else { ": " }
            ))
        })?;
        findings.extend(
            oxlint_findings(context.root, &parsed, &mut seen)?
                .into_iter()
                .filter(|finding| !environment.false_positive(context, finding)),
        );
    }
    Ok(findings)
}

fn reference_only(path: &Path) -> bool {
    let Some(value) = fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    else {
        return false;
    };
    value["references"].is_array()
        && ["files", "include", "extends"]
            .iter()
            .all(|key| value.get(key).is_none())
}

pub(super) fn typecheck(context: &Context<'_>, tool: &Tool) -> Vec<Diagnostic> {
    let mut visited = HashSet::new();
    let mut findings = Vec::new();
    for option in context.project_candidates.iter().filter(|path| {
        path.split('/').count() <= 4
            && ["tsconfig.json"].contains(&path.rsplit('/').next().unwrap_or(""))
    }) {
        let config = context.root.join(option);
        if reference_only(&config) {
            continue;
        }
        let cwd = config.parent().unwrap_or(context.root);
        let Ok(report) = tool.run(
            cwd,
            [
                "--noEmit",
                "--pretty",
                "false",
                "-p",
                &config.to_string_lossy(),
            ],
            TIMEOUT,
        ) else {
            continue;
        };
        for raw in report.stdout.lines().chain(report.stderr.lines()) {
            let Some(matched) = TSC_LINE.captures(raw.trim()) else {
                continue;
            };
            let Some(path) = path_relative(context.root, &cwd.join(&matched[1]).to_string_lossy())
            else {
                continue;
            };
            let code = format!("TS{}", &matched[5]);
            let (line, column) = (
                matched[2].parse().unwrap_or_default(),
                matched[3].parse().unwrap_or_default(),
            );
            if visited.insert((path.clone(), line, column, code.clone())) {
                findings.push(lint(format!("typescript/{code}"), super::severity(&matched[4]), path, line,
                    column, &matched[6], format!("Fix the underlying type — {code} is a hard contract violation, not a style nit."),
                    "TypeScript", false));
            }
        }
    }
    findings
}

pub(in crate::engines) fn expo_findings(output: &str) -> Vec<Diagnostic> {
    static END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+\s+checks failed").unwrap());
    static SLUG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^a-z0-9]+").unwrap());
    let lines = output.lines().map(str::trim).collect::<Vec<_>>();
    if let Some(message) = lines.iter().find(|line| line.starts_with("ConfigError:")) {
        return vec![lint(
            "expo-doctor/config-error",
            Severity::Warning,
            "package.json",
            0,
            0,
            *message,
            "Install project dependencies, then re-run `slopdetector scan`.",
            "Expo",
            false,
        )];
    }
    let Some(start) = lines
        .iter()
        .position(|line| line.contains("Possible issues detected:"))
    else {
        return Vec::new();
    };
    let mut groups = Vec::<(&str, Vec<&str>)>::new();
    for line in lines
        .into_iter()
        .skip(start + 1)
        .take_while(|line| !END.is_match(line))
    {
        if let Some(title) = line.strip_prefix("✖ ") {
            groups.push((title.trim(), Vec::new()));
        } else if !line.is_empty()
            && line != "Advice:"
            && let Some((_, details)) = groups.last_mut()
        {
            details.push(line);
        }
    }
    groups
        .into_iter()
        .map(|(title, details)| {
            let lower = title.to_ascii_lowercase();
            let slugged = SLUG.replace_all(&lower, "-");
            let slug = slugged.trim_matches('-');
            let name = if slug.is_empty() { "issue" } else { slug };
            lint(
                format!("expo-doctor/{name}"),
                Severity::Warning,
                "package.json",
                0,
                0,
                format!("Expo Doctor: {title}"),
                details.join(" "),
                "Expo",
                false,
            )
        })
        .collect()
}

pub(super) fn expo(context: &Context<'_>, tool: &Tool) -> Vec<Diagnostic> {
    if !context
        .root
        .ancestors()
        .any(|directory| directory.join("node_modules/expo/package.json").is_file())
    {
        return Vec::new();
    }
    let Ok(result) = tool.run(
        context.root,
        [&context.root.to_string_lossy(), "--verbose"],
        TIMEOUT,
    ) else {
        return Vec::new();
    };
    expo_findings(&format!("{}\n{}", result.stdout, result.stderr))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_native_oxlint_rule_and_location() {
        let mut seen = HashSet::new();
        let data = json!({"diagnostics": [
            {"message": "Variable 'unused' is declared but never used", "code":"eslint(no-unused-vars)",
             "severity":"warning","filename":"src/a.ts","labels":[{"span":{"line":2,"column":3}}]}
        ]});
        let reports = oxlint_findings(Path::new("/scan"), &data, &mut seen).unwrap();
        assert_eq!(reports[0].rule, "eslint/no-unused-vars");
        assert_eq!(reports[0].file_path, "src/a.ts");
        assert_eq!(reports[0].line, 2);
    }

    #[test]
    fn expo_preserves_issue_title_details_and_advice() {
        let findings = expo_findings(
            "Checks\nPossible issues detected:\n✖ Check package versions\nOne package differs.\nAdvice:\nInstall the recommended version.\n1 checks failed\n",
        );
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].rule, "expo-doctor/check-package-versions");
        assert_eq!(
            findings[0].help,
            "One package differs. Install the recommended version."
        );
    }
}
