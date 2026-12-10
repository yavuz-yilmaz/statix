use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde_json::Value;

use crate::discovery::{Mode, ignore_matchers};
use crate::engines::{lint::expo_findings, tools::find_executable};
use crate::scan::Prepared;

use super::external;
use super::journal::{Journal, inside};

const TIMEOUT: Duration = Duration::from_secs(30 * 60);
pub(super) const LABEL: &str = "Expo dependency alignment";
const PROJECT_FILES: &[&str] = &[
    "package.json",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
    "app.json",
    "app.config.json",
    "app.config.js",
    "app.config.ts",
    "app.config.mjs",
    "app.config.cjs",
];

static FORBIDDEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"The package "([^"]+)" should not be installed directly"#).unwrap()
});
static PACKAGE_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:@[a-zA-Z0-9][a-zA-Z0-9._-]*/)?[a-zA-Z0-9][a-zA-Z0-9._-]*$").unwrap()
});

pub(super) enum Plan {
    Scheduled,
    Skipped(&'static str),
    NotExpo,
}

fn package(root: &Path) -> Result<Option<Value>> {
    inside(root, "package.json")?
        .map(|path| {
            let bytes = fs::read(path)?;
            serde_json::from_slice::<Value>(&bytes).context("Read package.json")
        })
        .transpose()
}

fn exists(root: &Path, file: &str) -> bool {
    fs::symlink_metadata(root.join(file)).is_ok()
}

pub(super) fn plan(prepared: &Prepared) -> Plan {
    let root = &prepared.root;
    let Ok(Some(manifest)) = package(root) else {
        return Plan::NotExpo;
    };
    let is_expo = ["dependencies", "devDependencies"].into_iter().any(|key| {
        manifest[key]["expo"]
            .as_str()
            .is_some_and(|version| !version.is_empty())
    });
    if !is_expo {
        return Plan::NotExpo;
    }
    if !prepared.config.lint.expo_doctor {
        return Plan::Skipped("Expo Doctor is not enabled");
    }
    let (ignore, excludes) = ignore_matchers(root, &prepared.config.exclude);
    let include = crate::discovery::matcher(&prepared.config.include, false);
    let omitted = PROJECT_FILES.iter().any(|path| {
        exists(root, path)
            && (ignore.is_match(path)
                || excludes.is_match(path)
                || (!prepared.config.include.is_empty() && !include.is_match(path))
                || (prepared.mode != Mode::Full
                    && !prepared.scope.candidates.iter().any(|entry| entry == path)))
    });
    if omitted {
        return Plan::Skipped(
            "the write scope excludes an existing manifest, lockfile, or Expo config",
        );
    }
    if !root
        .ancestors()
        .any(|folder| folder.join("node_modules/expo/package.json").is_file())
    {
        return Plan::Skipped("Expo is not installed for this project");
    }
    Plan::Scheduled
}

struct Report {
    status: ExitStatus,
    text: String,
}

fn invoke(program: PathBuf, args: &[&str], root: &Path) -> Result<Report> {
    let mut command = Command::new(program);
    command.args(args);
    let (status, stdout, stderr) = external::run(command, root, None, TIMEOUT)?;
    let stdout = external::tail(stdout)?;
    let stderr = external::tail(stderr)?;
    Ok(Report {
        status,
        text: format!("{stdout}\n{stderr}").trim().to_owned(),
    })
}

fn doctor(root: &Path) -> Result<Report> {
    if let Some(executable) = find_executable("expo-doctor") {
        return invoke(executable, &[&root.to_string_lossy(), "--verbose"], root);
    }
    let executable =
        find_executable("npx").context("Expo Doctor requires the expo-doctor or npx command")?;
    invoke(
        executable,
        &["--yes", "expo-doctor", &root.to_string_lossy(), "--verbose"],
        root,
    )
}

fn forbidden(report: &str, manifest: &Value) -> BTreeSet<String> {
    FORBIDDEN
        .captures_iter(report)
        .filter_map(|capture| capture.get(1).map(|name| name.as_str()))
        .filter(|name| {
            PACKAGE_NAME.is_match(name)
                && ["dependencies", "devDependencies", "optionalDependencies"]
                    .iter()
                    .any(|key| manifest[*key].get(name).is_some())
        })
        .map(str::to_owned)
        .collect()
}

fn align(root: &Path) -> Result<Option<usize>> {
    let report = doctor(root)?;
    let previous = expo_findings(&report.text).len();
    if previous == 0 {
        return Ok(None);
    }
    let npx = find_executable("npx").context("Expo dependency alignment requires npx")?;
    if let Ok(Some(manifest)) = package(root)
        && let Some(npm) = find_executable("npm")
    {
        let packages = forbidden(&report.text, &manifest);
        if !packages.is_empty() {
            let mut args = vec!["uninstall", "--"];
            args.extend(packages.iter().map(String::as_str));
            let _ = invoke(npm, &args, root);
        }
    }
    let applied = invoke(npx.clone(), &["--yes", "expo", "install", "--fix"], root)?;
    if !applied.status.success() {
        let checked = invoke(npx, &["--yes", "expo", "install", "--check"], root)?;
        ensure!(
            checked.status.success(),
            "Expo dependency check failed: {}",
            checked.text
        );
    }
    Ok(Some(previous))
}

pub(super) fn apply(prepared: &Prepared, journal: &mut Journal) -> Result<Option<(usize, usize)>> {
    let before = journal.before_external(PROJECT_FILES)?;
    let action = align(&prepared.root);
    let recorded = journal.after_external(before);
    match (action, recorded) {
        (Ok(Some(previous)), Ok(())) => {
            let remaining = expo_findings(&doctor(&prepared.root)?.text).len();
            Ok(Some((previous, remaining)))
        }
        (Ok(None), Ok(())) => Ok(None),
        (Err(error), Ok(())) => Err(error),
        (Ok(_), Err(error)) => Err(error),
        (Err(error), Err(record_error)) => Err(record_error.context(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_removes_valid_packages_declared_in_the_manifest() {
        let manifest = json!({
            "dependencies": {"@expo/vector-icons": "1", "weird": "2", "--global": "3"},
            "devDependencies": {"expo-modules-core": "1"},
        });
        let lines = [
            "@expo/vector-icons",
            "expo-modules-core",
            "elsewhere",
            "../weird",
            "--global",
            "@expo/vector-icons",
        ]
        .map(|name| format!("The package \"{name}\" should not be installed directly"));
        let packages = forbidden(&lines.join("\n"), &manifest);
        assert!(
            packages
                .iter()
                .eq(["@expo/vector-icons", "expo-modules-core"].iter())
        );
    }
}
