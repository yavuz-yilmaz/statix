use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, ensure};

use crate::engines::tools::{batches, find_executable};
use crate::model::{Language, SourceFile};
use crate::scan::Prepared;

use super::external;
use super::journal::{Journal, inside};

pub(super) fn wanted(prepared: &Prepared) -> bool {
    prepared.config.lint.csharp["projectEvaluation"].as_bool() == Some(true)
        && source_files(prepared).next().is_some()
}

fn source_files(prepared: &Prepared) -> impl Iterator<Item = &SourceFile> {
    prepared
        .scope
        .files
        .iter()
        .chain(&prepared.scope.test_files)
        .filter(|file| file.language == Language::CSharp)
}

pub(super) fn format(prepared: &Prepared, journal: &mut Journal) -> Result<()> {
    let Some(tool) = find_executable("dotnet") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let workspace = scratch.path().join("source");
    fs::create_dir(&workspace)?;
    let tool_home = scratch.path().join("dotnet");
    fs::create_dir(&tool_home)?;
    let mut selected = Vec::new();
    let mut config_files = BTreeSet::new();
    for source in source_files(prepared) {
        let Some(path) = inside(&prepared.root, &source.path)? else {
            continue;
        };
        let Some(contents) = journal.current(&source.path, source.text.as_bytes()) else {
            continue;
        };
        for directory in path
            .ancestors()
            .skip(1)
            .take_while(|dir| dir.starts_with(&prepared.root))
        {
            let relative = directory
                .strip_prefix(&prepared.root)?
                .join(".editorconfig");
            config_files.insert(relative);
        }
        write(&workspace, Path::new(&source.path), contents)?;
        selected.push(source.path.clone());
    }
    if selected.is_empty() {
        return Ok(());
    }
    for file in config_files {
        if let Some(text) = effective_config(&prepared.root, &file)? {
            write(&workspace, &file, text.as_bytes())?;
        }
    }
    for batch in batches(&selected) {
        let mut command = Command::new(&tool);
        command
            .args([
                "format",
                "whitespace",
                ".",
                "--folder",
                "--verbosity",
                "quiet",
                "--include",
            ])
            .args(batch.iter().map(|name| PathBuf::from(".").join(name)))
            .env("DOTNET_CLI_HOME", &tool_home)
            .env("DOTNET_CLI_TELEMETRY_OPTOUT", "1")
            .env("DOTNET_SKIP_FIRST_TIME_EXPERIENCE", "1")
            .env("DOTNET_GENERATE_ASPNET_CERTIFICATE", "false");
        let (status, stdout, stderr) =
            external::run(command, &workspace, None, Duration::from_secs(180))?;
        ensure!(
            status.success(),
            "dotnet format failed ({status}): {}\n{}",
            external::tail(stdout)?,
            external::tail(stderr)?
        );
    }
    let selected: BTreeSet<_> = selected.into_iter().collect();
    for source in source_files(prepared).filter(|source| selected.contains(&source.path)) {
        let path = Path::new(&source.path);
        let Some(current) = journal
            .current(&source.path, source.text.as_bytes())
            .map(<[u8]>::to_vec)
        else {
            continue;
        };
        let formatted = fs::read(workspace.join(path))
            .with_context(|| format!("Find formatted C# file {}", path.display()))?;
        if formatted != current {
            journal.apply(&source.path, &current, Some(&formatted))?;
        }
    }
    Ok(())
}

fn write(workspace: &Path, file: &Path, data: &[u8]) -> Result<()> {
    let path = workspace.join(file);
    fs::create_dir_all(path.parent().context("C# formatter path has no parent")?)?;
    fs::write(path, data)?;
    Ok(())
}

fn effective_config(root: &Path, file: &Path) -> Result<Option<String>> {
    let found = inside(root, &file.to_string_lossy())?;
    if let Some(path) = found {
        let contents = fs::read_to_string(path)?;
        if file
            .parent()
            .is_some_and(|parent| parent.as_os_str().is_empty())
        {
            return Ok(Some(format!("root = true\n{contents}")));
        }
        return Ok(Some(contents));
    }
    Ok((file
        .parent()
        .is_some_and(|parent| parent.as_os_str().is_empty()))
    .then(|| "root = true\n".into()))
}
