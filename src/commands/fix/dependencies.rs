use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use crate::discovery::Mode;
use crate::engines::tools::find_executable;
use crate::scan::Prepared;

use super::external;
use super::journal::{Journal, inside};

mod pnpm;

const DEPENDENCY_FIELDS: &[&str] = &[
    "dependencies",
    "devDependencies",
    "peerDependencies",
    "optionalDependencies",
];
const AUDIT_TIMEOUT: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Copy)]
pub(super) enum Audit {
    Npm(&'static str),
    Pnpm,
}

impl Audit {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Npm(_) => "npm",
            Self::Pnpm => "pnpm",
        }
    }

    pub(super) fn lock(self) -> &'static str {
        match self {
            Self::Npm(lock) => lock,
            Self::Pnpm => "pnpm-lock.yaml",
        }
    }
}

fn selected(prepared: &Prepared, path: &str) -> bool {
    prepared.mode == Mode::Full || prepared.scope.candidates.iter().any(|entry| entry == path)
}

pub(super) fn selected_files(prepared: &Prepared) -> Option<Audit> {
    let has_file = |name: &str| prepared.root.join(name).is_file() && selected(prepared, name);
    if !has_file("package.json") {
        return None;
    }
    if has_file("pnpm-lock.yaml") {
        return Some(Audit::Pnpm);
    }
    ["npm-shrinkwrap.json", "package-lock.json"]
        .into_iter()
        .find(|lock| has_file(lock))
        .map(Audit::Npm)
}

pub(super) fn audit(prepared: &Prepared, target: Audit, journal: &mut Journal) -> Result<()> {
    match target {
        Audit::Npm(lock) => npm_audit(prepared, lock, journal),
        Audit::Pnpm => {
            if pnpm::audit(prepared, journal)? {
                return Ok(());
            }
            if let Some(lock) = ["npm-shrinkwrap.json", "package-lock.json"]
                .into_iter()
                .find(|name| selected(prepared, name) && prepared.root.join(name).is_file())
            {
                npm_audit(prepared, lock, journal)?;
            }
            Ok(())
        }
    }
}

fn npm_audit(prepared: &Prepared, lockfile: &str, journal: &mut Journal) -> Result<()> {
    let root = &prepared.root;
    let Some(npm) = find_executable("npm") else {
        return Ok(());
    };
    let manifest = read_project_file(root, "package.json")?;
    let lock = read_project_file(root, lockfile)?;
    let manifest_config: Value = serde_json::from_slice(&manifest)?;
    if manifest_config.get("workspaces").is_some() {
        return Ok(());
    }
    let scratch = tempfile::tempdir()?;
    fs::write(scratch.path().join("package.json"), &manifest)?;
    fs::write(scratch.path().join(lockfile), &lock)?;
    let mut command = Command::new(npm);
    command.args([
        "audit",
        "fix",
        "--package-lock-only",
        "--ignore-scripts",
        "--no-fund",
        "--no-progress",
        "--json",
    ]);
    let (status, mut stdout, stderr) = external::run(command, scratch.path(), None, AUDIT_TIMEOUT)?;
    let mut output = Vec::new();
    stdout.read_to_end(&mut output)?;
    let report: Value = serde_json::from_slice(&output).context("npm audit did not return JSON")?;
    ensure!(
        status.success() || status.code() == Some(1) && report.get("metadata").is_some(),
        "npm audit fix failed: {}",
        external::tail(stderr)?
    );
    ensure!(
        report.get("error").is_none(),
        "npm audit fix failed: {}",
        report["error"]
    );
    let after_manifest = fs::read(scratch.path().join("package.json"))?;
    let after_lock = fs::read(scratch.path().join(lockfile))?;
    let new_config: Value = serde_json::from_slice(&after_manifest)?;
    let before_lock: Value = serde_json::from_slice(&lock)?;
    let after_lock_config: Value = serde_json::from_slice(&after_lock)?;
    ensure!(
        preserves_versions(&manifest_config, &new_config)
            && preserves_lock(&before_lock, &after_lock_config),
        "npm audit fix proposed a version downgrade"
    );
    if manifest != after_manifest {
        journal.apply("package.json", &manifest, Some(&after_manifest))?;
    }
    if lock != after_lock {
        journal.apply(lockfile, &lock, Some(&after_lock))?;
    }
    Ok(())
}

fn read_project_file(root: &Path, name: &str) -> Result<Vec<u8>> {
    let path =
        inside(root, name)?.with_context(|| format!("{name} must be a regular project file"))?;
    Ok(fs::read(path)?)
}

fn preserves_versions(before: &Value, after: &Value) -> bool {
    DEPENDENCY_FIELDS.iter().all(|field| {
        let Some(old) = before[field].as_object() else {
            return true;
        };
        old.iter()
            .all(|(name, previous)| no_downgrade(previous, &after[field][name]))
    })
}

fn preserves_lock(before: &Value, after: &Value) -> bool {
    let Some(old) = before["packages"].as_object() else {
        return true;
    };
    old.iter()
        .filter(|(path, _)| !path.is_empty())
        .all(|(path, previous)| {
            no_downgrade(&previous["version"], &after["packages"][path]["version"])
        })
}

fn no_downgrade(previous: &Value, updated: &Value) -> bool {
    match (
        previous.as_str().and_then(semver_start),
        updated.as_str().and_then(semver_start),
    ) {
        (Some(old), Some(new)) => new >= old,
        _ => true,
    }
}

fn semver_start(value: &str) -> Option<[u64; 3]> {
    let value = value.trim().trim_start_matches(['^', '~', '=', 'v']);
    let mut parts = value.split('.');
    let numeric = |part: &str| {
        let digits = part
            .as_bytes()
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        part[..digits].parse().ok()
    };
    Some([
        numeric(parts.next()?)?,
        parts.next().and_then(numeric).unwrap_or(0),
        parts.next().and_then(numeric).unwrap_or(0),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn refuses_version_decreases_in_fix_results() {
        let before = json!({"dependencies": {"a": "^2.1.3", "b": "1.5.0"}});
        assert!(preserves_versions(
            &before,
            &json!({"dependencies": {"a": "^2.1.4", "b": "v1.5.0"}})
        ));
        assert!(!preserves_versions(
            &before,
            &json!({"dependencies": {"a": "^2.1.2", "b": "1.6.1"}})
        ));
        assert!(!preserves_lock(
            &json!({"packages": {"node_modules/a": {"version": "2.1.3"}}}),
            &json!({"packages": {"node_modules/a": {"version": "2.0.0"}}}),
        ));
    }
}
