use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use crate::discovery::Mode;
use crate::model::{Diagnostic, EngineName, SourceFile};
use crate::scan::{self, Options, Prepared};

mod dependencies;
mod dotnet;
mod edits;
mod expo;
mod external;
mod journal;
mod unused;

use journal::{Journal, inside};

#[derive(Default)]
pub struct FixOptions {
    pub mode: Mode,
    pub dry_run: bool,
    pub safe: bool,
    pub force: bool,
    pub prompt: bool,
    pub checks: Vec<String>,
    pub run_checks: bool,
    pub check_timeout_ms: Option<u64>,
}

struct Settings<'a> {
    options: &'a FixOptions,
    format: bool,
    lint: bool,
    audit: Option<dependencies::Audit>,
    expo: expo::Plan,
    checks: &'a [String],
    timeout: Duration,
}

pub fn fix(directory: &Path, options: FixOptions, out: &mut impl Write) -> Result<i32> {
    ensure!(
        !(options.dry_run && options.prompt),
        "--dry-run cannot be combined with --prompt"
    );
    ensure!(
        !(options.safe && options.force),
        "--safe cannot be combined with --force"
    );
    let mut prepared = scan::prepare(
        directory,
        Options {
            mode: options.mode.clone(),
            drop_baseline: true,
            ..Options::default()
        },
    )?;
    let timeout_ms = options
        .check_timeout_ms
        .unwrap_or(prepared.config.fix.check_timeout_ms);
    ensure!(
        timeout_ms > 0,
        "Project check timeout must be a positive number of milliseconds"
    );
    let checks = checks(&prepared, &options);
    let audit = (options.force
        && prepared.config.enabled(EngineName::Security)
        && prepared.config.security.audit)
        .then(|| dependencies::selected_files(&prepared))
        .flatten();
    let settings = Settings {
        options: &options,
        format: prepared.config.enabled(EngineName::Format),
        lint: prepared.config.enabled(EngineName::Lint) && !options.safe,
        audit,
        expo: if options.force {
            expo::plan(&prepared)
        } else {
            expo::Plan::NotExpo
        },
        checks: &checks,
        timeout: Duration::from_millis(timeout_ms),
    };

    // The edits use explicit file targets. A full lint/format rescan can evaluate
    // a project (Clippy, RuboCop, .NET) and may act on a different file set.
    prepared.config.engines.insert(EngineName::Format, false);
    prepared.config.engines.insert(EngineName::Lint, false);
    prepared.config.security.audit = false;
    if options.safe {
        prepared.config.quality.knip = "off".into();
    }

    if options.dry_run {
        let plan = plan_files(&prepared, &options)?;
        for edit in &plan {
            writeln!(
                out,
                "{} {}",
                if edit.next.is_some() {
                    "Update"
                } else {
                    "Remove"
                },
                edit.path
            )?;
        }
        write_external_plan(&prepared, &settings, out)?;
        if let Some(audit) = settings.audit {
            writeln!(
                out,
                "Review updates from {} audit for package.json and {}",
                audit.label(),
                audit.lock(),
            )?;
        }
        match settings.expo {
            expo::Plan::Scheduled => writeln!(out, "Review {}", expo::LABEL)?,
            expo::Plan::Skipped(reason) => writeln!(out, "{} skipped: {reason}", expo::LABEL)?,
            expo::Plan::NotExpo => {}
        }
        if !checks.is_empty() {
            writeln!(out, "Project checks skipped during dry-run")?;
        }
        writeln!(out, "Preview. No changes applied.")?;
        return Ok(0);
    }

    let mut journal = Journal::acquire(&prepared.root)?;
    let result = execute(&prepared, &settings, &mut journal, out);
    match result {
        Ok(0) => Ok(0),
        Ok(code) => {
            journal.rollback()?;
            writeln!(out, "Project checks failed. Repair edits rolled back.")?;
            Ok(code)
        }
        Err(error) => {
            journal
                .rollback()
                .with_context(|| format!("Repair failed: {error:#}"))?;
            Err(error)
        }
    }
}

fn checks(prepared: &Prepared, options: &FixOptions) -> Vec<String> {
    let configured = if options.run_checks {
        &prepared.config.fix.checks[..]
    } else {
        &[][..]
    };
    configured
        .iter()
        .chain(&options.checks)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .collect()
}

fn write_external_plan(
    prepared: &Prepared,
    settings: &Settings<'_>,
    out: &mut impl Write,
) -> Result<()> {
    if settings.format || settings.lint {
        let found = prepared
            .scope
            .files
            .iter()
            .chain(&prepared.scope.test_files)
            .map(|file| file.language.as_str())
            .collect::<BTreeSet<_>>();
        writeln!(
            out,
            "Review formatter/linter automation for: {}",
            found.into_iter().collect::<Vec<_>>().join(", ")
        )?;
    }
    if settings.format && dotnet::wanted(prepared) {
        writeln!(
            out,
            "Review .NET whitespace formatting for selected C# files"
        )?;
    }
    Ok(())
}

struct Plan {
    path: String,
    before: Vec<u8>,
    next: Option<Vec<u8>>,
}

fn plan_files(prepared: &Prepared, options: &FixOptions) -> Result<Vec<Plan>> {
    let report = prepared.run();
    let lint_findings = if !options.safe && prepared.config.enabled(EngineName::CodeQuality) {
        unused::lint_findings(prepared)
    } else {
        Vec::new()
    };
    let diagnostics: Vec<_> = report.diagnostics().chain(&lint_findings).collect();
    let mut by_path: BTreeMap<&str, Vec<&Diagnostic>> = BTreeMap::new();
    for diagnostic in &diagnostics {
        by_path
            .entry(&diagnostic.file_path)
            .or_default()
            .push(diagnostic);
    }
    let removable: BTreeSet<_> = if options.force {
        let selected = prepared
            .scope
            .candidates
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        diagnostics
            .iter()
            .filter(|d| d.rule == "knip/files" && selected.contains(d.file_path.as_str()))
            .map(|d| d.file_path.as_str())
            .collect()
    } else {
        BTreeSet::new()
    };
    let mut edits = Vec::new();
    for source in prepared
        .scope
        .files
        .iter()
        .chain(&prepared.scope.test_files)
    {
        if removable.contains(source.path.as_str()) {
            continue;
        }
        let Some(findings) = by_path.get(source.path.as_str()) else {
            continue;
        };
        let file_name = Path::new(&source.path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        let mut value = edits::revise(
            source.language,
            file_name,
            &source.text,
            findings,
            options.safe,
        );
        if !options.safe && prepared.config.enabled(EngineName::CodeQuality) {
            value = unused::revise(source, value, findings);
        }
        if value != source.text {
            edits.push(Plan {
                path: source.path.clone(),
                before: source.text.as_bytes().to_vec(),
                next: Some(value.into_bytes()),
            });
        }
    }
    for path in removable {
        if let Some(full) = inside(&prepared.root, path)? {
            edits.push(Plan {
                path: path.into(),
                before: fs::read(full)?,
                next: None,
            });
        }
    }
    if !options.safe
        && prepared
            .scope
            .candidates
            .iter()
            .any(|entry| entry == "package.json")
        && let Some(plan) = unused_dependencies(&prepared.root, &diagnostics)?
    {
        edits.push(plan);
    }
    Ok(edits)
}

fn unused_dependencies(root: &Path, diagnostics: &[&Diagnostic]) -> Result<Option<Plan>> {
    let candidates: Vec<_> = diagnostics
        .iter()
        .filter_map(|diagnostic| {
            let (key, label) = match diagnostic.rule.as_str() {
                "knip/dependencies" => ("dependencies", "Unused dependency: "),
                "knip/devDependencies" => ("devDependencies", "Unused devDependency: "),
                _ => return None,
            };
            diagnostic
                .message
                .strip_prefix(label)
                .map(|name| (key, name))
        })
        .collect();
    if candidates.is_empty() {
        return Ok(None);
    }
    let Some(path) = inside(root, "package.json")? else {
        return Ok(None);
    };
    let before = fs::read(path)?;
    let mut manifest: Value = serde_json::from_slice(&before)?;
    let mut changed = false;
    for (key, name) in candidates {
        if let Some(group) = manifest.get_mut(key).and_then(Value::as_object_mut) {
            changed |= group.shift_remove(name).is_some();
        }
    }
    if !changed {
        return Ok(None);
    }
    let mut value = Vec::new();
    let mut serializer = serde_json::Serializer::with_formatter(
        &mut value,
        serde_json::ser::PrettyFormatter::with_indent(b"\t"),
    );
    serde::Serialize::serialize(&manifest, &mut serializer)?;
    value.push(b'\n');
    Ok(Some(Plan {
        path: "package.json".into(),
        before,
        next: Some(value),
    }))
}

fn execute(
    prepared: &Prepared,
    settings: &Settings<'_>,
    journal: &mut Journal,
    out: &mut impl Write,
) -> Result<i32> {
    let edits = plan_files(prepared, settings.options)?;
    let plans = edits
        .iter()
        .map(|plan| (plan.path.as_str(), plan))
        .collect::<BTreeMap<_, _>>();
    for source in prepared
        .scope
        .files
        .iter()
        .chain(&prepared.scope.test_files)
    {
        let plan = plans.get(source.path.as_str()).copied();
        apply_source(prepared, source, plan, settings, journal)?;
    }
    for plan in edits {
        if !prepared
            .scope
            .files
            .iter()
            .chain(&prepared.scope.test_files)
            .any(|file| file.path == plan.path)
        {
            journal.apply(&plan.path, &plan.before, plan.next.as_deref())?;
        }
    }
    if settings.format && dotnet::wanted(prepared) {
        dotnet::format(prepared, journal)?;
    }
    if let Some(audit) = settings.audit {
        dependencies::audit(prepared, audit, journal)?;
    }
    match settings.expo {
        expo::Plan::Scheduled => {
            if let Some((before, after)) = expo::apply(prepared, journal)? {
                writeln!(
                    out,
                    "{}: {before} findings before, {after} after.",
                    expo::LABEL
                )?;
            } else {
                writeln!(out, "{}: 0 findings.", expo::LABEL)?;
            }
        }
        expo::Plan::Skipped(reason) => writeln!(out, "{} skipped: {reason}", expo::LABEL)?,
        expo::Plan::NotExpo => {}
    }
    for script in settings.checks {
        let (status, output) = external::run_check(&prepared.root, script, settings.timeout)
            .with_context(|| format!("Project check: {script}"))?;
        if status != 0 {
            writeln!(out, "Project check failed ({status}): {script}")?;
            if !output.is_empty() {
                writeln!(out, "{output}")?;
            }
            return Ok(status);
        }
    }
    writeln!(out, "{} file(s) updated.", journal.count())?;
    if settings.options.prompt {
        let mut reloaded = scan::prepare(
            &prepared.root,
            Options {
                mode: prepared.mode.clone(),
                drop_baseline: true,
                ..Options::default()
            },
        )?;
        reloaded.config = prepared.config.clone();
        let report = reloaded.run();
        writeln!(
            out,
            "Review the remaining findings and preserve observable behavior."
        )?;
        for finding in report.diagnostics() {
            writeln!(
                out,
                "- {}:{} {} {}",
                finding.file_path, finding.line, finding.rule, finding.message
            )?;
        }
    }
    Ok(0)
}

fn apply_source(
    prepared: &Prepared,
    source: &SourceFile,
    plan: Option<&Plan>,
    settings: &Settings<'_>,
    journal: &mut Journal,
) -> Result<()> {
    let original = source.text.as_bytes();
    let revision = match plan {
        Some(plan) => match &plan.next {
            Some(next) => std::str::from_utf8(next)?,
            None => return journal.apply(&source.path, original, None),
        },
        None => &source.text,
    };
    let mut data = revision.to_owned();
    let context = prepared.context();
    if settings.lint
        && let Some(linted) = external::lint(&context, source, &data, settings.options.force)
            .with_context(|| format!("Lint {}", source.path))?
    {
        data = linted;
    }
    if settings.format
        && let Some(formatted) = external::format(&context, source, &data, settings.options.safe)
            .with_context(|| format!("Format {}", source.path))?
    {
        data = formatted;
    }
    if original != data.as_bytes() {
        journal.apply(&source.path, original, Some(data.as_bytes()))?;
    }
    Ok(())
}
