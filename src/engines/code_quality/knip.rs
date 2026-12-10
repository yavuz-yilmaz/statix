use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use crate::engines::Context;
use crate::engines::tools::{Tool, numeric, path_relative};
use crate::model::{Diagnostic, EngineName, Severity};

const ENGINE: EngineName = EngineName::CodeQuality;
const CONFIG: &[&str] = &[
    "knip.json",
    "knip.jsonc",
    ".knip.json",
    ".knip.jsonc",
    "knip.ts",
    "knip.js",
    "knip.config.ts",
    "knip.config.js",
];
const NAMES: &[(&str, &str, bool)] = &[
    ("dependencies", "Unused dependency", true),
    ("devDependencies", "Unused devDependency", true),
    ("unlisted", "Unlisted dependency", true),
    ("unresolved", "Unresolved import", true),
    ("binaries", "Unlisted binary", true),
    ("exports", "Unused export", false),
    ("types", "Unused type", false),
    ("duplicates", "Duplicate export", false),
];
const SETUP_HELP: &str = "Unused files, exports and dependencies were not checked. Add a knip config file (for example knip.json) or add knip to devDependencies to enable the check, or set quality.knip: always to run it without that setup.";
const FAILURE_HELP: &str = "Knip did not finish, so unused files, exports and dependencies were not checked. Run `npx knip` to see the error.";

fn manifest(directory: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(directory.join("package.json")).ok()?).ok()
}

fn uses_knip(directory: &Path) -> bool {
    manifest(directory).is_some_and(|pkg| {
        pkg.get("knip").is_some()
            || [
                "dependencies",
                "devDependencies",
                "peerDependencies",
                "optionalDependencies",
            ]
            .iter()
            .any(|field| pkg[*field].get("knip").is_some())
    }) || CONFIG.iter().any(|name| directory.join(name).is_file())
}

fn is_workspace(directory: &Path) -> bool {
    directory.join("pnpm-workspace.yaml").is_file()
        || manifest(directory).is_some_and(|pkg| {
            pkg["workspaces"].is_array() || pkg["workspaces"]["packages"].is_array()
        })
}

fn notice(reason: &str, help: &str) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(
        ENGINE,
        "knip/skipped",
        Severity::Info,
        "package.json",
        0,
        0,
        format!("Unused code check skipped: {reason}"),
        help,
    );
    diagnostic.category = "Dead Code".into();
    diagnostic
}

pub(super) fn run(context: &Context<'_>) -> Vec<Diagnostic> {
    let mode = context.config.quality.knip.as_str();
    if mode == "off" || manifest(context.root).is_none() {
        return Vec::new();
    }
    let workspace = context
        .root
        .ancestors()
        .find(|ancestor| is_workspace(ancestor));
    let workspace_uses_knip = workspace.is_some_and(uses_knip);
    if mode == "auto" && !workspace_uses_knip && !uses_knip(context.root) {
        return vec![notice("Knip is not set up in this project", SETUP_HELP)];
    }
    let Some(tool) = Tool::available("knip") else {
        return vec![notice(
            "the bundled Knip was not found",
            "Install Knip and add it to SLOPDETECTOR_TOOL_DIR or PATH.",
        )];
    };
    let cwd = workspace
        .filter(|_| workspace_uses_knip)
        .unwrap_or(context.root);
    let response = tool.run(
        cwd,
        ["--no-progress", "--reporter", "json", "--no-exit-code"],
        Duration::from_secs(60),
    );
    match response {
        Ok(report) => {
            if report.stdout.trim().is_empty() {
                return vec![notice("Knip produced no output", FAILURE_HELP)];
            }
            report.json().map_or_else(
                || vec![notice("Knip output could not be read", FAILURE_HELP)],
                |report| parse_report(context.root, cwd, &report),
            )
        }
        Err(error) => {
            let reason = if error.kind() == std::io::ErrorKind::TimedOut {
                "Knip timed out"
            } else {
                "Knip failed to run"
            };
            vec![notice(reason, FAILURE_HELP)]
        }
    }
}

fn parse_report(root: &Path, cwd: &Path, report: &Value) -> Vec<Diagnostic> {
    let normalize = |name: &str| path_relative(root, &cwd.join(name).to_string_lossy());
    let mut findings = Vec::new();
    let mut files = BTreeSet::new();
    let entries = |array: &Value| array.as_array().cloned().unwrap_or_default();
    for file in entries(&report["files"]) {
        if let Some(path) = file.as_str().and_then(normalize) {
            files.insert(path);
        }
    }
    for file in entries(&report["issues"]) {
        let Some(path) = file["file"].as_str().and_then(normalize) else {
            continue;
        };
        if file["files"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
        {
            files.insert(path.clone());
        }
        for &(name, message, dependency) in NAMES {
            if name == "binaries" && path.contains(".github/workflows/") {
                continue;
            }
            for item in entries(&file[name]) {
                let symbol = item["name"]
                    .as_str()
                    .or_else(|| item["symbol"].as_str())
                    .unwrap_or("unknown");
                let severity = if matches!(name, "unlisted" | "unresolved") {
                    Severity::Error
                } else {
                    Severity::Warning
                };
                let help = match name {
                    "dependencies" | "devDependencies" => {
                        "This package is listed in package.json but not imported anywhere. Remove it with `npm uninstall` or `slopdetector fix`."
                    }
                    "unlisted" => {
                        "This package is imported in code but not declared in package.json. Run `npm install` to add it."
                    }
                    "unresolved" => {
                        "This import cannot be resolved. Check for typos or missing packages."
                    }
                    "binaries" => "This binary is used but its package is not in package.json.",
                    _ => "",
                };
                let mut diagnostic = Diagnostic::new(
                    ENGINE,
                    format!("knip/{name}"),
                    severity,
                    &path,
                    numeric(&item, "line"),
                    numeric(&item, "col"),
                    format!("{message}: {symbol}"),
                    help,
                );
                diagnostic.category = if dependency {
                    "Dependencies"
                } else {
                    "Dead Code"
                }
                .into();
                diagnostic.fixable = matches!(
                    name,
                    "dependencies" | "devDependencies" | "exports" | "types" | "duplicates"
                );
                findings.push(diagnostic);
            }
        }
    }
    let mut file_findings: Vec<_> = files
        .into_iter()
        .map(|path| {
            let mut diagnostic = Diagnostic::new(
                ENGINE,
                "knip/files",
                Severity::Warning,
                path,
                0,
                0,
                "Unused file",
                "This file is not imported by any other file in the project.",
            );
            diagnostic.category = "Dead Code".into();
            diagnostic
        })
        .collect();
    file_findings.append(&mut findings);
    file_findings
}
