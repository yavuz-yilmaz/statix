use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, ensure};
use chrono::Utc;
use serde_json::{Value, json};

use crate::baseline;
use crate::config;
use crate::discovery;
use crate::model::{EngineName, Language};
use crate::report::{self, Report, VERSION};
use crate::scan::{self, Options, Prepared};
use crate::scoring::{self, CATALOGUE};

pub mod agent;
pub mod background;
mod fix;
pub mod hooks;
mod install_tools;
mod mcp;
pub use fix::{FixOptions, fix};
pub use install_tools::{Installation, install as install_tools};
pub use mcp::mcp;

const HISTORY: &str = "history.jsonl";

pub fn doctor(
    directory: &Path,
    mut options: Options,
    machine: bool,
    out: &mut impl Write,
) -> Result<i32> {
    options.explain_scope = true;
    let prepared = scan::prepare(directory, options)?;
    let engines = EngineName::ALL
        .into_iter()
        .map(|name| (name.as_str(), prepared.config.enabled(name)))
        .collect::<std::collections::BTreeMap<_, _>>();
    let tools: &[(&str, Language)] = &[
        ("biome", Language::TypeScript),
        ("oxlint", Language::TypeScript),
        ("knip", Language::TypeScript),
        ("ruff", Language::Python),
        ("gofmt", Language::Go),
        ("golangci-lint", Language::Go),
        ("cargo", Language::Rust),
        ("rubocop", Language::Ruby),
        ("php-cs-fixer", Language::Php),
        ("java", Language::Java),
        ("google-java-format", Language::Java),
        ("checkstyle", Language::Java),
        ("pmd", Language::Java),
        ("spotbugs", Language::Java),
        ("dependency-check", Language::Java),
        ("scalafmt", Language::Scala),
        ("dotnet", Language::CSharp),
        ("roslynator", Language::CSharp),
        ("jb", Language::CSharp),
        ("clang-format", Language::Cpp),
        ("cppcheck", Language::Cpp),
        ("clang-tidy", Language::Cpp),
    ];
    let available = |name: &str| {
        if name == "ruff" {
            return crate::engines::tools::ruff(&prepared.context()).is_some();
        }
        crate::engines::tools::Tool::available(name).is_some()
    };
    let tools = tools
        .iter()
        .filter(|(_, lang)| {
            prepared
                .scope
                .files
                .iter()
                .chain(&prepared.scope.test_files)
                .any(|file| {
                    file.language == *lang
                        || (*lang == Language::TypeScript && file.language == Language::JavaScript)
                })
        })
        .map(|(name, _)| (*name, available(name)))
        .collect::<std::collections::BTreeMap<_, _>>();
    if machine {
        report::write_json(
            &json!({
                "projectRoot": prepared.root,
                "languages": prepared.scope.languages(),
                "frameworks": discovery::frameworks(&prepared.root),
                "coverage": prepared.scope.coverage,
                "engines": engines,
                "tools": tools,
            }),
            out,
        )?;
    } else {
        writeln!(out, "Languages: {}", prepared.scope.languages().join(", "))?;
        for (engine, enabled) in engines {
            writeln!(
                out,
                "{engine}: {}",
                if enabled { "enabled" } else { "disabled" }
            )?;
        }
        for (tool, available) in tools {
            writeln!(
                out,
                "{tool}: {}",
                if available { "available" } else { "missing" }
            )?;
        }
    }
    Ok(0)
}

fn executable(directory: &Path, name: &str) -> bool {
    let path = directory.join(name);
    path.is_file()
        || (cfg!(windows)
            && ["exe", "cmd", "bat"]
                .iter()
                .any(|ext| path.with_extension(ext).is_file()))
}

pub fn init(directory: &Path, strict: bool, ci: bool, out: &mut impl Write) -> Result<i32> {
    let root = directory.canonicalize()?;
    ensure!(root.is_dir(), "Not a directory: {}", root.display());
    let dir = config::find_config_dir(&root)
        .filter(|directory| directory.parent() == Some(root.as_path()))
        .unwrap_or_else(|| root.join(config::PROJECT_DIR));
    fs::create_dir_all(&dir)?;
    let yaml = config::yaml_file(&dir, "config");
    let min_score = if strict { 85 } else { 70 };
    write_new(
        &yaml,
        &format!("version: 1\nci:\n  failBelow: {min_score}\n"),
        out,
    )?;
    write_new(
        &config::yaml_file(&dir, "rules"),
        "# Project architecture rules\nrules: []\n",
        out,
    )?;
    if ci {
        let workflow = root.join(".github/workflows/statix.yml");
        fs::create_dir_all(workflow.parent().context("missing workflow directory")?)?;
        write_new(&workflow, include_str!("../../data/workflow.yml"), out)?;
    }
    Ok(0)
}

fn write_new(path: &Path, text: &str, out: &mut impl Write) -> Result<()> {
    match OpenOptions::new().create_new(true).write(true).open(path) {
        Ok(mut file) => {
            file.write_all(text.as_bytes())?;
            writeln!(out, "Created {}", path.display())?;
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            writeln!(out, "Already exists: {}", path.display())?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

pub fn baseline(directory: &Path, prune: bool, out: &mut impl Write) -> Result<i32> {
    let prepared = scan::prepare(
        directory,
        Options {
            drop_baseline: true,
            ..Options::default()
        },
    )?;
    let config = config::load(&prepared.root)?;
    let path = config.ci.baseline.as_deref().map_or_else(
        || config::project_file(&prepared.root, "ci-baseline.json"),
        |path| prepared.root.join(path),
    );
    let mut report = prepared.run();
    let result = if prune {
        let original = baseline::load(&path)?
            .with_context(|| format!("baseline {} does not exist", path.display()))?;
        let (_, stale) = baseline::apply(&prepared.root, &path, &mut report.results, None);
        baseline::prune(original, stale)
    } else {
        let incomplete = report
            .results
            .iter()
            .filter(|result| result.failed || !result.missing_tools.is_empty())
            .map(|result| result.engine.as_str())
            .collect::<Vec<_>>();
        ensure!(
            incomplete.is_empty(),
            "baseline requires a complete scan. Check: {}",
            incomplete.join(", ")
        );
        baseline::build(&prepared.root, &report.results)
    };
    baseline::write(&path, &result)?;
    writeln!(
        out,
        "{} findings recorded in {}",
        result
            .entries
            .iter()
            .map(|entry| entry.count)
            .sum::<usize>(),
        path.display()
    )?;
    Ok(0)
}

pub fn rules(
    directory: &Path,
    machine: bool,
    search: Option<&str>,
    out: &mut impl Write,
) -> Result<i32> {
    let mut rules = EngineName::ALL.into_iter().filter_map(|engine| {
        CATALOGUE.catalog.get(&engine).map(|ids| (engine, ids))
    }).flat_map(|(engine, ids)| ids.iter().map(move |id| {
        json!({"engine": engine, "id": id, "description": CATALOGUE.labels.get(id), "scoreImpact": scoring::impact(id)})
    })).collect::<Vec<_>>();
    let root = directory.canonicalize()?;
    if let Some(dir) = config::find_config_dir(&root) {
        let path = config::yaml_file(&dir, "rules");
        if let Ok(source) = fs::read_to_string(path)
            && let Ok(custom) = serde_yaml::from_str::<Value>(&source)
            && let Some(entries) = custom["rules"].as_array()
        {
            for entry in entries {
                if let Some(name) = entry["name"].as_str() {
                    rules.push(
                        json!({"engine": "architecture", "id": format!("arch/{name}"),
                        "severity": entry["severity"], "description": entry["message"]}),
                    );
                }
            }
        }
    }
    if let Some(search) = search {
        let search = search.to_ascii_lowercase();
        rules.retain(|rule| {
            ["id", "description"].iter().any(|key| {
                rule[*key]
                    .as_str()
                    .is_some_and(|text| text.to_ascii_lowercase().contains(&search))
            })
        });
    }
    if machine {
        report::write_json(&json!({"rules": rules}), out)?;
    } else {
        for entry in rules {
            writeln!(
                out,
                "{}  {}",
                entry["id"].as_str().unwrap_or_default(),
                entry["description"].as_str().unwrap_or_default()
            )?;
        }
    }
    Ok(0)
}

pub fn record_history(prepared: &Prepared, report: &Report) {
    use std::io::IsTerminal;
    if prepared.mode != discovery::Mode::Full
        || !io::stdout().is_terminal()
        || std::env::var_os("CI").is_some()
        || std::env::var_os("SLOPDETECTOR_NO_HISTORY").is_some()
        || std::env::var_os("STATIX_NO_HISTORY").is_some()
        || std::env::var_os("AISLOP_NO_HISTORY").is_some()
    {
        return;
    }
    let Some(score) = report.score() else { return };
    let path = config::project_file(&prepared.root, HISTORY);
    if fs::create_dir_all(path.parent().expect("history directory")).is_err() {
        return;
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let totals = report.summary();
        let value = json!({
            "timestamp": Utc::now().to_rfc3339(), "score": score,
            "errors": totals.errors, "warnings": totals.warnings,
            "fileCount": report.coverage.supported_files, "version": VERSION,
        });
        let _ = writeln!(file, "{value}");
    }
}

pub fn trend(directory: &Path, limit: usize, out: &mut impl Write) -> Result<i32> {
    let source = match fs::read_to_string(config::project_file(directory, HISTORY)) {
        Ok(source) => source,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            writeln!(out, "No local score history. Run a full interactive scan.")?;
            return Ok(0);
        }
        Err(error) => return Err(error.into()),
    };
    let records = source
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .take(limit)
        .collect::<Vec<_>>();
    for record in records.iter().rev() {
        let timestamp = record["timestamp"].as_str().unwrap_or_default();
        let score = record["score"].as_u64().unwrap_or_default();
        writeln!(out, "{timestamp}  {score}/100")?;
    }
    Ok(0)
}

pub fn badge(
    directory: &Path,
    machine: bool,
    explicit: Option<(&str, &str)>,
    out: &mut impl Write,
) -> Result<i32> {
    let name = if let Some((owner, repo)) = explicit {
        ensure!(
            valid_name(owner) && valid_name(repo),
            "Invalid GitHub owner or repository"
        );
        format!("{owner}/{repo}")
    } else {
        let origin = Command::new("git")
            .current_dir(directory)
            .args(["remote", "get-url", "origin"])
            .output()?;
        ensure!(
            origin.status.success(),
            "The repository has no origin remote"
        );
        let origin = String::from_utf8_lossy(&origin.stdout);
        github_repo(origin.trim())
            .context("Origin is not a GitHub repository")?
            .to_owned()
    };
    let url = format!("https://scanaislop.com/{name}");
    let badge = format!("https://badges.scanaislop.com/score/{name}.svg");
    let markdown = format!("[![Aislop score]({badge})]({url})");
    if machine {
        report::write_json(
            &json!({"repo":name,"url":url,"badgeUrl":badge,"markdown":markdown}),
            out,
        )?;
    } else {
        writeln!(out, "{url}\n{markdown}")?;
    }
    Ok(0)
}

fn github_repo(remote: &str) -> Option<&str> {
    let name = remote
        .strip_prefix("https://github.com/")
        .or_else(|| remote.strip_prefix("git@github.com:"))
        .or_else(|| remote.strip_prefix("ssh://git@github.com/"))?;
    let name = name.strip_suffix(".git").unwrap_or(name);
    let (owner, repo) = name.split_once('/')?;
    (valid_name(owner) && valid_name(repo)).then_some(name)
}

fn valid_name(part: &str) -> bool {
    !part.is_empty()
        && part != "."
        && part != ".."
        && part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub fn update(directory: &Path, out: &mut impl Write) -> Result<i32> {
    use std::process::Stdio;
    writeln!(out, "Installed: {VERSION}")?;
    let root = directory.canonicalize()?;
    let origin = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["remote", "get-url", "origin"])
        .output()?;
    if !origin.status.success() {
        writeln!(
            out,
            "Configure an origin in the statix source checkout to check for updates."
        )?;
        return Ok(0);
    }
    let origin = String::from_utf8_lossy(&origin.stdout);
    ensure!(
        github_repo(origin.trim()).is_some(),
        "Update checking requires a GitHub origin"
    );
    let source = fs::read_to_string(root.join("Cargo.toml"))?;
    let manifest: toml::Value = toml::from_str(&source)?;
    ensure!(
        manifest
            .get("package")
            .and_then(|package| package.get("name"))
            .and_then(toml::Value::as_str)
            == Some(env!("CARGO_PKG_NAME")),
        "Choose the statix source checkout"
    );
    let remote = Command::new("git")
        .arg("-C")
        .arg(&root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .args(["ls-remote", "--tags", "--refs", origin.trim(), "v[0-9]*"])
        .output()?;
    ensure!(remote.status.success(), "Unable to read tags from GitHub");
    let tags = String::from_utf8_lossy(&remote.stdout);
    let versions = tags
        .lines()
        .filter_map(|line| line.split_once("refs/tags/v").map(|(_, version)| version))
        .filter_map(|version| {
            let [major, minor, patch] = version.split('.').collect::<Vec<_>>().try_into().ok()?;
            Some((
                major.parse::<u32>().ok()?,
                minor.parse::<u32>().ok()?,
                patch.parse::<u32>().ok()?,
            ))
        })
        .max();
    if let Some((major, minor, patch)) = versions {
        writeln!(out, "Latest tagged release: {major}.{minor}.{patch}")?;
    } else {
        writeln!(out, "No stable release tag was found.")?;
    }
    Ok(0)
}
