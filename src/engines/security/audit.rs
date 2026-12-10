use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::Value;

use super::finding;
use crate::engines::Context;
use crate::engines::tools::{Tool, enabled, field, path_relative};
use crate::model::{Diagnostic, Language, Severity};

const VULNERABLE: &str = "security/vulnerable-dependency";
const SKIPPED: &str = "security/dependency-audit-skipped";

pub(super) fn scope(context: &Context<'_>) -> bool {
    context.full_scan
        || context.candidates.iter().any(|file| {
            let name = file.rsplit('/').next().unwrap_or("");
            matches!(
                name,
                "package.json"
                    | "package-lock.json"
                    | "npm-shrinkwrap.json"
                    | "pnpm-lock.yaml"
                    | "pnpm-workspace.yaml"
                    | "bun.lock"
                    | "bun.lockb"
                    | "yarn.lock"
                    | "go.mod"
                    | "go.sum"
                    | "Cargo.toml"
                    | "Cargo.lock"
                    | "pyproject.toml"
                    | "setup.py"
                    | "setup.cfg"
                    | "Pipfile"
                    | "Pipfile.lock"
                    | "poetry.lock"
                    | "uv.lock"
                    | "pom.xml"
                    | "build.gradle"
                    | "build.gradle.kts"
                    | "build.sbt"
                    | "packages.lock.json"
                    | "Directory.Packages.props"
                    | "Directory.Build.props"
            ) || name.ends_with(".csproj")
                || name.ends_with(".lock")
                || name.starts_with("requirements")
        })
}

pub(super) fn scan(context: &Context<'_>) -> Vec<Diagnostic> {
    if !scope(context) {
        return Vec::new();
    }
    let timeout = Duration::from_millis(context.config.security.audit_timeout);
    let languages: BTreeSet<_> = context
        .project_files
        .iter()
        .map(|file| file.language)
        .collect();
    let has_file = |name| context.root.join(name).is_file();
    let mut tasks: Vec<Audit> = Vec::new();
    if languages.contains(&Language::JavaScript) || languages.contains(&Language::TypeScript) {
        if has_file("pnpm-lock.yaml") {
            tasks.push(Audit::JavaScript("pnpm"));
        } else if has_file("bun.lock") || has_file("bun.lockb") {
            tasks.push(Audit::JavaScript("bun"));
        } else if has_file("package-lock.json") || has_file("package.json") {
            tasks.push(Audit::JavaScript("npm"));
        }
    }
    if languages.contains(&Language::Python)
        && [
            "requirements.txt",
            "pyproject.toml",
            "setup.py",
            "setup.cfg",
            "Pipfile",
            "poetry.lock",
        ]
        .into_iter()
        .any(has_file)
        && Tool::available("pip-audit").is_some()
    {
        tasks.push(Audit::Python);
    }
    if languages.contains(&Language::Go) && Tool::available("govulncheck").is_some() {
        tasks.push(Audit::Go);
    }
    if languages.contains(&Language::Rust) && Tool::available("cargo-audit").is_some() {
        tasks.push(Audit::Rust);
    }
    if (languages.contains(&Language::CSharp)
        || context
            .project_candidates
            .iter()
            .any(|path| path.ends_with(".csproj")))
        && enabled(&context.config.lint.csharp, "projectEvaluation", false)
        && Tool::available("dotnet").is_some()
    {
        tasks.push(Audit::Dotnet);
    }
    use rayon::prelude::*;
    tasks
        .into_par_iter()
        .map(|task| task.run(context.root, timeout))
        .collect::<Vec<_>>()
        .into_iter()
        .flatten()
        .collect()
}

enum Audit {
    JavaScript(&'static str),
    Python,
    Go,
    Rust,
    Dotnet,
}

impl Audit {
    fn run(self, root: &Path, timeout: Duration) -> Vec<Diagnostic> {
        match self {
            Self::JavaScript("pnpm") => {
                let findings = js_audit(root, "pnpm", timeout);
                if findings.iter().any(|entry| entry.rule == SKIPPED)
                    && root.join("package-lock.json").is_file()
                {
                    js_audit(root, "npm", timeout)
                } else {
                    findings
                }
            }
            Self::JavaScript(name) => js_audit(root, name, timeout),
            Self::Python => python(root, timeout),
            Self::Go => golang(root, timeout),
            Self::Rust => cargo(root, timeout),
            Self::Dotnet => dotnet(root, timeout),
        }
    }
}

fn skipped(name: &str, missing_lock: bool, help: impl Into<String>) -> Diagnostic {
    let message = if missing_lock {
        format!("Dependency audit skipped ({name} audit): lockfile is missing")
    } else {
        format!("Dependency audit did not complete ({name} audit)")
    };
    finding("package.json", SKIPPED, Severity::Info, 0, message, help)
}

fn js_audit(root: &Path, name: &str, timeout: Duration) -> Vec<Diagnostic> {
    let Some(tool) = Tool::available(name) else {
        return vec![skipped(
            name,
            false,
            format!("Failed to run {name} audit: executable not found"),
        )];
    };
    let output = match tool.run(root, ["audit", "--json"], timeout) {
        Ok(report) => {
            if report.stdout.trim().is_empty() && report.status.success() {
                return Vec::new();
            }
            let Some(data) = report.json() else {
                return if report.status.success() {
                    Vec::new()
                } else {
                    vec![skipped(
                        name,
                        false,
                        format!("Failed to run {name} audit: {}", report.stderr.trim()),
                    )]
                };
            };
            data
        }
        Err(error) => {
            return vec![skipped(
                name,
                false,
                format!("Failed to run {name} audit: {error}"),
            )];
        }
    };
    let error = &output["error"];
    if error["code"] == "ENOLOCK" {
        return vec![skipped(
            name,
            true,
            field(
                error,
                "detail",
                "Generate a lockfile, then re-run `slopdetector scan` for dependency vulnerability checks.",
            ),
        )];
    }
    if error["code"].is_string() || error["summary"].is_string() {
        return vec![skipped(
            name,
            false,
            field(
                error,
                "detail",
                field(
                    error,
                    "summary",
                    "Re-run dependency audit directly to inspect the underlying error.",
                ),
            ),
        )];
    }
    if name == "bun" {
        return parse_bun(&output);
    }
    if let Some(advisories) = output["advisories"].as_object() {
        let mut items = BTreeMap::<String, Vulnerability>::new();
        for (key, entry) in advisories.iter().filter(|(_, entry)| entry.is_object()) {
            let package = field(
                entry,
                "module_name",
                field(entry, "name", field(entry, "package", key)),
            );
            let recommendation = field(entry, "recommendation", field(entry, "title", ""));
            push(
                &mut items,
                package,
                field(entry, "severity", "moderate"),
                recommendation,
                false,
            );
        }
        return diagnostics(items, name);
    }
    let Some(vulnerabilities) = output["vulnerabilities"].as_object() else {
        return Vec::new();
    };
    let manifest = read_manifest(root);
    let carries_root = |row: &Value| {
        row["via"]
            .as_array()
            .is_some_and(|via| via.iter().any(Value::is_object))
    };
    let require_root = vulnerabilities.values().any(carries_root);
    let mut items = BTreeMap::<String, Vulnerability>::new();
    for (name, entry) in vulnerabilities {
        if !entry.is_object() || require_root && !carries_root(entry) {
            continue;
        }
        let direct = entry["isDirect"] == true;
        let fix = &entry["fixAvailable"];
        let recommendation = if fix == false && direct {
            "no automatic fix".into()
        } else if fix == false {
            "transitive — needs override or parent upgrade".into()
        } else if fix == true && !direct {
            "transitive — may need override or parent upgrade".into()
        } else if fix.is_object() {
            recommend(name, entry, fix, manifest.as_ref())
        } else {
            String::new()
        };
        let dev_only = manifest
            .as_ref()
            .is_some_and(|metadata| !runtime_dependency(name, vulnerabilities, &metadata.runtime));
        push(
            &mut items,
            name,
            field(entry, "severity", "moderate"),
            &recommendation,
            dev_only,
        );
    }
    diagnostics(items, name)
}

#[derive(Default)]
struct Manifest {
    runtime: HashSet<String>,
    versions: BTreeMap<String, Vec<String>>,
}

fn read_manifest(root: &Path) -> Option<Manifest> {
    let text = fs::read(root.join("package.json")).ok()?;
    let package: Value = serde_json::from_slice(&text).ok()?;
    let mut manifest = Manifest::default();
    add_manifest(&package, &mut manifest);
    let globs = package["workspaces"]
        .as_array()
        .or_else(|| package["workspaces"]["packages"].as_array());
    if let Some(patterns) = globs {
        let patterns: Vec<_> = patterns.iter().filter_map(Value::as_str).collect();
        collect_workspace_manifests(root, &patterns, &mut manifest);
    } else if let Ok(data) = fs::read_to_string(root.join("pnpm-workspace.yaml"))
        && let Ok(workspace) = serde_yaml::from_str::<Value>(&data)
        && let Some(entries) = workspace["packages"].as_array()
    {
        let patterns: Vec<_> = entries.iter().filter_map(Value::as_str).collect();
        collect_workspace_manifests(root, &patterns, &mut manifest);
    }
    Some(manifest)
}

fn collect_workspace_manifests(root: &Path, patterns: &[&str], manifest: &mut Manifest) {
    let globs: Vec<_> = patterns
        .iter()
        .filter_map(|raw| {
            let excluded = raw.starts_with('!');
            let qualified = format!(
                "{}/package.json",
                raw.trim_start_matches('!').trim_end_matches('/')
            );
            globset::GlobBuilder::new(&qualified)
                .literal_separator(true)
                .build()
                .ok()
                .map(|glob| (excluded, glob.compile_matcher()))
        })
        .collect();
    if globs.is_empty() {
        return;
    }
    for entry in ignore::WalkBuilder::new(root)
        .hidden(true)
        .max_depth(Some(12))
        .build()
        .filter_map(Result::ok)
    {
        let path = entry.path();
        if path.file_name().and_then(|part| part.to_str()) != Some("package.json") {
            continue;
        }
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        let included = globs
            .iter()
            .any(|(excluded, glob)| !excluded && glob.is_match(relative));
        if !included
            || globs
                .iter()
                .any(|(excluded, glob)| *excluded && glob.is_match(relative))
        {
            continue;
        }
        if let Ok(data) = fs::read(path)
            && let Ok(value) = serde_json::from_slice::<Value>(&data)
        {
            add_manifest(&value, manifest);
        }
    }
}

fn add_manifest(package: &Value, manifest: &mut Manifest) {
    for name in [
        "dependencies",
        "devDependencies",
        "optionalDependencies",
        "peerDependencies",
    ] {
        let Some(dependencies) = package[name].as_object() else {
            continue;
        };
        for (dependency, version) in dependencies {
            if name != "devDependencies" {
                manifest.runtime.insert(dependency.clone());
            }
            if let Some(version) = version.as_str() {
                manifest
                    .versions
                    .entry(dependency.clone())
                    .or_default()
                    .push(version.into());
            }
        }
    }
}

fn runtime_dependency<'a>(
    name: &'a str,
    entries: &'a serde_json::Map<String, Value>,
    runtime: &HashSet<String>,
) -> bool {
    let mut pending = vec![name];
    let mut visited = HashSet::new();
    while let Some(name) = pending.pop() {
        if runtime.contains(name) {
            return true;
        }
        if !visited.insert(name) {
            continue;
        }
        if let Some(effect) = entries
            .get(name)
            .and_then(|entry| entry["effects"].as_array())
        {
            pending.extend(effect.iter().filter_map(Value::as_str));
        }
    }
    false
}

static VERSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\d+)(?:\.(\d+))?(?:\.(\d+))?").unwrap());
static RANGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<\s*(\d+\.\d+\.\d+)\s*$").unwrap());

fn version(text: &str) -> Option<[u64; 3]> {
    let c = VERSION.captures(text)?;
    Some([1, 2, 3].map(|i| {
        c.get(i)
            .and_then(|item| item.as_str().parse().ok())
            .unwrap_or_default()
    }))
}

fn recommend(package: &str, record: &Value, fix: &Value, manifest: Option<&Manifest>) -> String {
    let Some(name) = fix["name"].as_str() else {
        return String::new();
    };
    let Some(patched) = fix["version"].as_str() else {
        return String::new();
    };
    let downgrade = fix["isSemVerMajor"] == true
        && manifest
            .and_then(|m| m.versions.get(name))
            .is_some_and(|specifications| {
                specifications
                    .iter()
                    .any(|specification| version(patched) < version(specification))
            });
    if !downgrade {
        return format!("upgrade to {name}@{patched}");
    }
    let ranges = record["via"].as_array().and_then(|advisories| {
        advisories
            .iter()
            .map(|advisory| {
                RANGE
                    .captures(advisory["range"].as_str()?)?
                    .get(1)
                    .map(|bound| bound.as_str())
            })
            .collect::<Option<Vec<_>>>()
    });
    if let Some(override_version) =
        ranges.and_then(|bounds| bounds.into_iter().max_by_key(|bound| version(bound)))
    {
        format!("no safe direct fix: override \"{package}\" to ^{override_version}")
    } else {
        format!("no safe direct fix: npm would downgrade {name} to {patched}")
    }
}

#[derive(Default)]
struct Vulnerability {
    severity: String,
    reports: usize,
    recommendations: Vec<String>,
    dev_only: bool,
}

fn rank(severity: &str) -> u8 {
    match severity {
        "critical" => 4,
        "high" => 3,
        "moderate" | "medium" => 2,
        "low" => 1,
        _ => 0,
    }
}

fn level(severity: &str) -> Severity {
    if rank(severity) > 2 {
        Severity::Error
    } else {
        Severity::Warning
    }
}

fn push(
    items: &mut BTreeMap<String, Vulnerability>,
    package: &str,
    severity: &str,
    recommendation: &str,
    dev_only: bool,
) {
    let item = items.entry(package.into()).or_default();
    let severity = severity.to_ascii_lowercase();
    if item.reports == 0 || rank(&severity) > rank(&item.severity) {
        item.severity = severity;
    }
    item.reports += 1;
    item.dev_only = dev_only;
    if !recommendation.is_empty()
        && !item
            .recommendations
            .iter()
            .any(|value| value == recommendation)
    {
        item.recommendations.push(recommendation.into());
    }
}

fn diagnostics(items: BTreeMap<String, Vulnerability>, source: &str) -> Vec<Diagnostic> {
    items
        .into_iter()
        .map(|(name, item)| {
            let best = item
                .recommendations
                .iter()
                .filter(|entry| version(entry).is_some())
                .max_by_key(|entry| version(entry))
                .or(item.recommendations.first())
                .filter(|recommendation| {
                    !recommendation.trim().is_empty()
                        && !recommendation.eq_ignore_ascii_case("none")
                })
                .map_or("no fix available", |recommendation| recommendation.trim());
            let advisories = if item.reports > 1 {
                format!(" ({} advisories)", item.reports)
            } else {
                String::new()
            };
            let scope = if item.dev_only { ", dev-only" } else { "" };
            let mut diagnostic = finding(
                "package.json",
                VULNERABLE,
                if item.dev_only {
                    Severity::Info
                } else {
                    level(&item.severity)
                },
                0,
                format!("{name} ({}{scope}) — {best}{advisories}", item.severity),
                "",
            );
            diagnostic.detail = Some(source.into());
            diagnostic
        })
        .collect()
}

fn parse_bun(value: &Value) -> Vec<Diagnostic> {
    let mut items = BTreeMap::new();
    for (name, reports) in value.as_object().into_iter().flatten() {
        for entry in reports
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| item.is_object())
        {
            let recommendation = field(
                entry,
                "title",
                field(entry, "vulnerable_versions", field(entry, "url", "")),
            );
            push(
                &mut items,
                name,
                field(entry, "severity", "moderate"),
                recommendation,
                false,
            );
        }
    }
    diagnostics(items, "bun")
}

fn python(root: &Path, timeout: Duration) -> Vec<Diagnostic> {
    let Some(tool) = Tool::available("pip-audit") else {
        return Vec::new();
    };
    let requirements = root.join("requirements.txt");
    let arguments = if requirements.is_file() {
        vec!["--format=json", "-r", "requirements.txt"]
    } else if root.join("pyproject.toml").is_file() {
        vec!["--format=json", "."]
    } else {
        return Vec::new();
    };
    let Some(report) = tool
        .run(root, arguments, timeout)
        .ok()
        .and_then(|reply| reply.json())
    else {
        return Vec::new();
    };
    report["dependencies"].as_array().into_iter().flatten().filter(|package| {
        package["vulns"].as_array().is_some_and(|items| !items.is_empty())
    }).filter_map(|package| package["name"].as_str())
        .map(|name| finding("requirements.txt", VULNERABLE, Severity::Error, 0,
            format!("Vulnerable Python dependency: {name}"),
            format!("Run `slopdetector fix -f` to apply this fix — Upgrade {name} to fix known vulnerabilities")))
        .collect()
}

fn golang(root: &Path, timeout: Duration) -> Vec<Diagnostic> {
    let Some(tool) = Tool::available("govulncheck") else {
        return Vec::new();
    };
    let Ok(result) = tool.run(root, ["-json", "./..."], timeout) else {
        return Vec::new();
    };
    serde_json::Deserializer::from_str(&result.stdout)
        .into_iter::<Value>()
        .filter_map(Result::ok)
        .filter_map(|record| {
            let entry = record.get("vulnerability")?;
            let id = entry["id"].as_str()?;
            Some(finding(
                "go.mod",
                VULNERABLE,
                Severity::Error,
                0,
                format!("Go vulnerability: {id}"),
                format!(
                    "Run `slopdetector fix -f` to apply this fix — {}",
                    field(entry, "details", "")
                ),
            ))
        })
        .collect()
}

fn cargo(root: &Path, timeout: Duration) -> Vec<Diagnostic> {
    let Some(tool) = Tool::available("cargo") else {
        return Vec::new();
    };
    let Some(report) = tool
        .run(root, ["audit", "--json"], timeout)
        .ok()
        .and_then(|reply| reply.json())
    else {
        return Vec::new();
    };
    report["vulnerabilities"]["list"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let advisory = &item["advisory"];
            let id = advisory["id"].as_str()?;
            Some(finding(
                "Cargo.toml",
                VULNERABLE,
                Severity::Error,
                0,
                format!("Rust vulnerability: {id}"),
                format!(
                    "Run `slopdetector fix -f` to apply this fix — {}",
                    field(advisory, "title", "")
                ),
            ))
        })
        .collect()
}

fn dotnet(root: &Path, timeout: Duration) -> Vec<Diagnostic> {
    let Some(tool) = Tool::available("dotnet") else {
        return Vec::new();
    };
    let Some(report) = tool
        .run(
            root,
            [
                "list",
                "package",
                "--no-restore",
                "--vulnerable",
                "--include-transitive",
                "--format",
                "json",
            ],
            timeout,
        )
        .ok()
        .and_then(|reply| reply.json())
    else {
        return Vec::new();
    };
    let mut packages =
        BTreeMap::<(String, String, bool), (String, BTreeSet<(String, String)>)>::new();
    for project in report["projects"].as_array().into_iter().flatten() {
        let path = field(project, "path", "*.csproj");
        let Some(path) = path_relative(root, path) else {
            continue;
        };
        for framework in project["frameworks"].as_array().into_iter().flatten() {
            for (key, transitive) in [("topLevelPackages", false), ("transitivePackages", true)] {
                for package in framework[key].as_array().into_iter().flatten() {
                    let Some(id) = package["id"].as_str() else {
                        continue;
                    };
                    let entries: Vec<_> = package["vulnerabilities"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .collect();
                    if entries.is_empty() {
                        continue;
                    }
                    let row = packages
                        .entry((path.clone(), id.into(), transitive))
                        .or_insert_with(|| {
                            (
                                field(package, "resolvedVersion", "").into(),
                                BTreeSet::new(),
                            )
                        });
                    row.1.extend(entries.into_iter().map(|item| {
                        (
                            field(item, "severity", "moderate").to_ascii_lowercase(),
                            field(item, "advisoryurl", "").into(),
                        )
                    }));
                }
            }
        }
    }
    packages
        .into_iter()
        .map(|((project, package, transitive), (version, entries))| {
            let (severity, advisory) = entries
                .iter()
                .max_by_key(|(level, _)| rank(level))
                .expect("reported package has advisories");
            let scope = if transitive { " transitive" } else { "" };
            let count = if entries.len() > 1 {
                format!(" ({} advisories)", entries.len())
            } else {
                String::new()
            };
            let help = if advisory.is_empty() {
                format!("Upgrade {package} to a patched version.")
            } else {
                format!("See {advisory}; upgrade {package} to a patched version.")
            };
            let mut diagnostic = finding(
                project,
                VULNERABLE,
                level(severity),
                0,
                format!("{package}@{version} ({severity}){scope}{count}"),
                help,
            );
            diagnostic.detail = Some("dotnet".into());
            diagnostic
        })
        .collect()
}
