use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use crate::engines::tools::find_executable;
use crate::scan::Prepared;

use super::{
    AUDIT_TIMEOUT, Journal, external, preserves_versions, read_project_file, selected, semver_start,
};

const WORKSPACE: &str = "pnpm-workspace.yaml";
const LOCKFILE: &str = "pnpm-lock.yaml";

pub(super) fn audit(prepared: &Prepared, journal: &mut Journal) -> Result<bool> {
    let Some(tool) = find_executable("pnpm") else {
        return Ok(false);
    };
    let manifest = read_project_file(&prepared.root, "package.json")?;
    let manifest_config: Value = serde_json::from_slice(&manifest)?;
    if members(&manifest_config, "workspaces") {
        return Ok(false);
    }
    let lock = read_project_file(&prepared.root, LOCKFILE)?;
    let previous = lock_versions(&lock).context("Read pnpm lockfile")?;
    let workspace_name = prepared.root.join(WORKSPACE);
    let workspace = if workspace_name.is_file() {
        let contents = read_project_file(&prepared.root, WORKSPACE)?;
        let config: Value = serde_yaml::from_slice(&contents)?;
        if members(&config, "packages") {
            return Ok(false);
        }
        Some(contents)
    } else {
        None
    };
    let scratch = tempfile::tempdir()?;
    fs::write(scratch.path().join("package.json"), &manifest)?;
    fs::write(scratch.path().join(LOCKFILE), &lock)?;
    if let Some(contents) = &workspace {
        fs::write(scratch.path().join(WORKSPACE), contents)?;
    }

    let invoke = |mode: &str| {
        let mut command = Command::new(&tool);
        command
            .args(["audit", "--json", mode])
            .env("npm_config_ignore_scripts", "true");
        external::run(command, scratch.path(), None, Duration::from_secs(60))
    };
    let (mut status, stdout, stderr) = invoke("--fix=override")?;
    let mut report = external::tail(stdout)?;
    let mut errors = external::tail(stderr)?;
    if report.contains("ERR_PNPM_INVALID_FIX_OPTION")
        || errors.contains("ERR_PNPM_INVALID_FIX_OPTION")
    {
        let (legacy_status, stdout, stderr) = invoke("--fix")?;
        status = legacy_status;
        report = external::tail(stdout)?;
        errors = external::tail(stderr)?;
    }
    // Older releases use an audit endpoint that may be gone. The caller can use
    // an npm lockfile if this workspace intentionally contains one.
    if !matches!(status.code(), Some(0 | 1))
        || report.contains("\"error\"") && !report.contains("\"metadata\"")
        || errors.contains("410 Gone")
    {
        return Ok(false);
    }
    let after_manifest = fs::read(scratch.path().join("package.json"))?;
    let after_workspace = optional(&scratch.path().join(WORKSPACE))?;
    if manifest == after_manifest && workspace == after_workspace {
        return Ok(status.success());
    }
    if workspace != after_workspace && !selected(prepared, WORKSPACE) {
        return Ok(false);
    }
    if workspace.is_some() && after_workspace.is_none() {
        return Ok(false);
    }
    let after_config: Value = serde_json::from_slice(&after_manifest)?;
    ensure!(
        preserves_versions(&manifest_config, &after_config),
        "pnpm audit proposed a version downgrade"
    );

    let mut install = Command::new(&tool);
    install
        .args([
            "install",
            "--lockfile-only",
            "--ignore-scripts",
            "--no-frozen-lockfile",
        ])
        .env("npm_config_ignore_scripts", "true");
    let (installed, stdout, stderr) = external::run(install, scratch.path(), None, AUDIT_TIMEOUT)?;
    ensure!(
        installed.success(),
        "pnpm could not resolve the audit changes: {}\n{}",
        external::tail(stdout)?,
        external::tail(stderr)?,
    );
    let after_lock = fs::read(scratch.path().join(LOCKFILE))?;
    let updated = lock_versions(&after_lock).context("Read updated pnpm lockfile")?;
    ensure!(
        preserves_lock_versions(&previous, &updated),
        "pnpm audit proposed a locked version downgrade"
    );
    if after_manifest != manifest {
        journal.apply("package.json", &manifest, Some(&after_manifest))?;
    }
    if workspace != after_workspace
        && let Some(updated) = after_workspace
    {
        if let Some(original) = &workspace {
            journal.apply(WORKSPACE, original, Some(&updated))?;
        } else {
            journal.create(WORKSPACE, &updated)?;
        }
    }
    if after_lock != lock {
        journal.apply(LOCKFILE, &lock, Some(&after_lock))?;
    }
    Ok(true)
}

fn members(config: &Value, key: &str) -> bool {
    config
        .get(key)
        .is_some_and(|value| value.as_array().is_none_or(|entries| !entries.is_empty()))
}

fn optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(contents) => Ok(Some(contents)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

type Version = [u64; 3];

fn lock_versions(data: &[u8]) -> Result<BTreeMap<String, Version>> {
    let lock: Value = serde_yaml::from_slice(data)?;
    let mut versions = BTreeMap::<String, Version>::new();
    if let Some(packages) = lock["packages"].as_object() {
        for key in packages.keys() {
            let key = key.trim_start_matches('/');
            let identity = key.split('(').next().unwrap_or(key);
            let Some((package, version)) = identity
                .rsplit_once('@')
                .filter(|(package, _)| !package.is_empty())
                .or_else(|| identity.rsplit_once('/'))
            else {
                continue;
            };
            if let Some(version) = semver_start(version) {
                let highest = versions.entry(package.into()).or_insert(version);
                *highest = (*highest).max(version);
            }
        }
    }
    Ok(versions)
}

fn preserves_lock_versions(
    previous: &BTreeMap<String, Version>,
    updated: &BTreeMap<String, Version>,
) -> bool {
    previous
        .iter()
        .all(|(name, old)| updated.get(name).is_none_or(|new| new >= old))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_parses_scoped_and_legacy_packages_and_prevents_downgrades() -> Result<()> {
        let old = lock_versions(
            concat!(
                "packages:\n",
                "  '@org/package@1.2.3(peer@1.0.0)': {}\n",
                "  '/@org/package/2.0.0': {}\n",
                "  '/standalone/1.1.0': {}\n",
            )
            .as_bytes(),
        )?;
        assert_eq!(old["@org/package"], [2, 0, 0]);
        assert_eq!(old["standalone"], [1, 1, 0]);
        let next = lock_versions(b"packages:\n  '@org/package@1.2.4': {}\n")?;
        assert!(!preserves_lock_versions(&old, &next));
        Ok(())
    }
}
