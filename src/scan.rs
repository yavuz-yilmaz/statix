use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;
use std::time::Instant;

use anyhow::{Context as _, Result, ensure};
use regex::Regex;

use crate::baseline;
use crate::config::{self, Config};
use crate::discovery::{self, Changed, Mode, Scope};
use crate::engines::{self, Context};
use crate::model::{Diagnostic, EngineName, EngineResult, Severity};
use crate::report::Report;
use crate::scoring;

#[derive(Default)]
pub struct Options {
    pub mode: Mode,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub ignore: Vec<String>,
    pub jvm_security: bool,
    pub ruff: Option<String>,
    pub drop_baseline: bool,
    pub explain_scope: bool,
}

pub struct Prepared {
    pub root: PathBuf,
    pub config: Config,
    pub scope: Scope,
    pub mode: Mode,
    pub jvm_security: bool,
}

pub fn prepare(directory: &Path, options: Options) -> Result<Prepared> {
    let path = std::path::absolute(directory)?;
    let root = path
        .canonicalize()
        .with_context(|| format!("Path does not exist: {}", path.display()))?;
    ensure!(root.is_dir(), "Not a directory: {}", root.display());
    let mut config = config::load(&root)?;
    if options.jvm_security {
        ensure!(
            !config.security.jvm.is_null(),
            "Configure security.jvm before enabling --jvm-security."
        );
    }
    if options.drop_baseline {
        config.ci.baseline = None;
    }
    config.include.extend(options.include);
    config.exclude.extend(options.exclude);
    if let Some(ruff) = options.ruff {
        config.lint.ruff = ruff;
        config.lint.ruff_explicit = true;
    }
    for rule in options.ignore {
        config.rules.insert(rule.clone(), config::RuleSeverity::Off);
        for entry in &mut config.overrides {
            entry.rules.remove(&rule);
        }
    }
    let scope = discovery::collect(&root, &config, &options.mode)?;
    let prepared = Prepared {
        root,
        config,
        scope,
        mode: options.mode,
        jvm_security: options.jvm_security,
    };
    if !options.explain_scope
        && prepared.config.lint.ruff_explicit
        && (prepared.config.enabled(EngineName::Format)
            || prepared.config.enabled(EngineName::Lint))
        && prepared.scope.languages().contains(&"python")
    {
        ensure!(
            engines::tools::ruff(&prepared.context()).is_some(),
            "Python mode '{}' requires an available Ruff executable. Run statix doctor.",
            prepared.config.lint.ruff
        );
    }
    Ok(prepared)
}

impl Prepared {
    pub(crate) fn context(&self) -> Context<'_> {
        Context {
            root: &self.root,
            config: &self.config,
            files: &self.scope.files,
            test_files: &self.scope.test_files,
            project_files: &self.scope.project_files,
            candidates: &self.scope.candidates,
            project_candidates: &self.scope.project_candidates,
            full_scan: self.mode == Mode::Full,
            jvm_security: self.jvm_security,
        }
    }

    pub fn run(&self) -> Report {
        let start = Instant::now();
        let context = self.context();
        let mut results = engines::run(&context);
        self.filter_and_annotate(&mut results);
        let baseline = self.config.ci.baseline.as_ref().map(|path| {
            let paths = self.selected_source_paths();
            let (summary, _) = baseline::apply(
                &self.root,
                &self.root.join(path),
                &mut results,
                paths.as_ref(),
            );
            summary
        });
        let mut coverage = self.scope.coverage.clone();
        coverage.update(
            results
                .iter()
                .filter(|result| result.failed)
                .map(|result| result.engine)
                .collect(),
        );
        let score = scoring::calculate(
            results.iter().flat_map(|result| &result.diagnostics),
            coverage.supported_files,
            &self.config.scoring,
        );
        Report {
            coverage,
            score,
            results,
            elapsed_ms: start.elapsed().as_secs_f64() * 1_000.0,
            baseline,
        }
    }

    pub fn selected_source_paths(&self) -> Option<HashSet<String>> {
        (self.mode != Mode::Full).then(|| {
            self.scope
                .files
                .iter()
                .chain(&self.scope.test_files)
                .map(|file| file.path.clone())
                .collect()
        })
    }

    fn filter_and_annotate(&self, results: &mut [EngineResult]) {
        let (ignore, excludes) = discovery::ignore_matchers(&self.root, &self.config.exclude);
        let overrides = self
            .config
            .overrides
            .iter()
            .map(|entry| (discovery::matcher(&entry.files, false), &entry.rules))
            .collect::<Vec<_>>();
        let mut directives = HashMap::new();
        let loaded_sources: HashMap<_, _> = self
            .scope
            .project_files
            .iter()
            .chain(&self.scope.project_tests)
            .map(|source| (source.path.as_str(), source.text.as_str()))
            .collect();
        let changed = matches!(self.mode, Mode::Changes { .. })
            .then(|| discovery::changed_lines(&self.root, &self.mode));
        for engine in &mut *results {
            engine.diagnostics.retain_mut(|finding| {
                finding.file_path = local_path(&self.root, &finding.file_path);
                if ignore.is_match(&finding.file_path) || excludes.is_match(&finding.file_path) {
                    return false;
                }
                let mut severity = self.config.rules.get(&finding.rule);
                for (matcher, rules) in &overrides {
                    if matcher.is_match(&finding.file_path) {
                        severity = rules.get(&finding.rule).or(severity);
                    }
                }
                if severity.is_some_and(|rule| !rule.apply(&mut finding.severity)) {
                    return false;
                }
                let spans = directives
                    .entry(finding.file_path.clone())
                    .or_insert_with(|| {
                        if let Some(source) = loaded_sources.get(finding.file_path.as_str()) {
                            parse_directives(source)
                        } else {
                            read_source(&self.root, &finding.file_path)
                                .map_or_else(Vec::new, |text| parse_directives(&text))
                        }
                    });
                if spans.iter().any(|(line, rules)| {
                    (line.is_none() || *line == Some(finding.line))
                        && (rules.is_empty()
                            || rules.iter().any(|rule| {
                                finding.rule == *rule || finding.rule.ends_with(&format!("/{rule}"))
                            }))
                }) {
                    return false;
                }
                if let Some(changed) = &changed {
                    finding.change_context = Some(
                        match changed.get(&finding.file_path) {
                            _ if finding.line == 0 => "unknown",
                            Some(Changed::All) => "changed-line",
                            Some(Changed::Hunks(ranges))
                                if ranges.iter().any(|range| range.contains(&finding.line)) =>
                            {
                                "changed-line"
                            }
                            Some(Changed::Hunks(_)) => "existing-file-context",
                            None => "unknown",
                        }
                        .into(),
                    );
                }
                true
            });
        }
        dedupe_imports(results);
    }

    pub fn exit_code(&self, report: &Report) -> i32 {
        let failed = report.results.iter().any(|result| result.failed);
        let finding_fails = report.baseline.as_ref().map_or_else(
            || {
                report
                    .diagnostics()
                    .any(|finding| finding.severity == Severity::Error)
            },
            |baseline| baseline.new > 0,
        );
        let score_fails = report
            .score()
            .is_some_and(|score| f64::from(score) < self.config.ci.fail_below);
        let missing_fails = self.config.ci.fail_on_missing_tools
            && report
                .results
                .iter()
                .any(|result| !result.missing_tools.is_empty());
        i32::from(failed || finding_fails || score_fails || missing_fails)
    }
}

fn local_path(root: &Path, entry: &str) -> String {
    let path = Path::new(entry);
    let path = path.strip_prefix(root).unwrap_or(path);
    discovery::normalized_path(path).replace('\\', "/")
}

fn read_source(root: &Path, input: &str) -> Option<String> {
    let path = Path::new(input);
    if path
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return None;
    }
    let path = root.join(path).canonicalize().ok()?;
    if !path.starts_with(root) {
        return None;
    }
    fs::read_to_string(path).ok()
}

static SUPPRESS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?://|/\*+|\#|<!--|\*)\s*(?:statix|slopdetector|aislop)-ignore(?:-([A-Za-z][\w-]*))?([^\n]*)")
        .expect("constant directive regex")
});

static RULE_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z0-9@][\w@/.-]*").expect("constant rule token regex"));

pub(crate) fn contains_ignore_marker(text: &str) -> bool {
    text.contains("statix-ignore")
        || text.contains("slopdetector-ignore")
        || text.contains("aislop-ignore")
}

fn directive_start(line: &str) -> Option<regex::Captures<'_>> {
    if !contains_ignore_marker(line) {
        return None;
    }
    let mut quote = None;
    let mut escape = false;
    for (offset, ch) in line.char_indices() {
        if let Some(current) = quote {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == current {
                quote = None;
            }
        } else if matches!(ch, '\'' | '"' | '`') {
            quote = Some(ch);
        } else if matches!(ch, '/' | '#' | '<' | '*') {
            if ch == '*' && !line[..offset].trim().is_empty() {
                continue;
            }
            if let Some(captures) = SUPPRESS.captures(&line[offset..]) {
                let remainder = captures.get(2).map_or("", |m| m.as_str());
                if !remainder.starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == '-') {
                    return Some(captures);
                }
            }
        }
    }
    None
}

fn parse_directives(source: &str) -> Vec<(Option<usize>, Vec<String>)> {
    if !contains_ignore_marker(source) {
        return Vec::new();
    }
    source
        .lines()
        .enumerate()
        .filter_map(|(index, line)| {
            let parsed = directive_start(line)?;
            let target = match parsed.get(1).map_or("line", |m| m.as_str()) {
                "line" => Some(index + 1),
                "next-line" => Some(index + 2),
                "file" => None,
                _ => return None,
            };
            let rest = parsed.get(2).map_or("", |m| m.as_str());
            let rest = rest.split_once("--").map_or(rest, |(rules, _)| rules);
            let rules = RULE_TOKEN
                .find_iter(rest)
                .map(|m| m.as_str().to_owned())
                .collect();
            Some((target, rules))
        })
        .collect()
}

static SN_TEXT: LazyLock<[Regex; 3]> = LazyLock::new(|| {
    [
        Regex::new(r"^Imported symbol '([\w$]+)' is never used$").expect("constant import regex"),
        Regex::new(r"^Identifier '([\w$]+)' is imported but never used\.")
            .expect("constant import regex"),
        Regex::new(r"^`(?:\w+\.)*(\w+)` imported but unused").expect("constant import regex"),
    ]
});

fn import_key(finding: &Diagnostic) -> Option<(String, usize, String)> {
    let format = match finding.rule.as_str() {
        "ai-slop/unused-import" => &SN_TEXT[0],
        "eslint/no-unused-vars" => &SN_TEXT[1],
        "ruff/F401" => &SN_TEXT[2],
        _ => return None,
    };
    let symbol = format.captures(&finding.message)?.get(1)?.as_str();
    Some((finding.file_path.clone(), finding.line, symbol.to_owned()))
}

fn dedupe_imports(results: &mut [EngineResult]) {
    let rank = |severity| match severity {
        Severity::Error => 2,
        Severity::Warning => 1,
        Severity::Info => 0,
    };
    let mut preferred = HashMap::new();
    for (engine, result) in results.iter().enumerate() {
        for (index, finding) in result.diagnostics.iter().enumerate() {
            if let Some(key) = import_key(finding) {
                let level = rank(finding.severity);
                let is_lint = finding.engine == EngineName::Lint;
                if preferred.get(&key).is_none_or(|&(_, _, previous)| {
                    level > previous || (level == previous && is_lint)
                }) {
                    preferred.insert(key, (engine, index, level));
                }
            }
        }
    }
    for (engine, result) in results.iter_mut().enumerate() {
        let mut index = 0;
        result.diagnostics.retain(|finding| {
            let keep = import_key(finding)
                .and_then(|key| preferred.get(&key))
                .is_none_or(|&(e, i, _)| (e, i) == (engine, index));
            index += 1;
            keep
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn honors_only_valid_comment_directives() {
        let data = "s = 'https://x/statix-ignore-file'\n# statix-ignore-next-line ai-slop/r -- reviewed\nvalue = 1 # aislop-ignore-line\n# statix-ignore-fiel\n";
        let result = parse_directives(data);
        assert_eq!(
            result,
            [(Some(3), vec!["ai-slop/r".to_owned()]), (Some(3), vec![])]
        );
    }
}
