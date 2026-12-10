use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Component, Path};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256, Sha512};

use crate::engines::tools::{find_executable, managed_tools};
use crate::report::VERSION;

const UPSTREAM: &str = "0.24.0";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Installation {
    Standard,
    Go,
    Dotnet,
    Java,
    JvmSecurity,
}

#[derive(Deserialize)]
struct PinnedTool {
    version: String,
    url: String,
    sha256: String,
    asset: String,
    entry: String,
}

#[derive(Deserialize)]
struct GoTool {
    sha256: String,
    asset: String,
}

#[derive(Deserialize)]
struct AnalyzerPackage {
    version: String,
    sha512: String,
}

pub fn install(mode: Installation, out: &mut impl Write) -> Result<i32> {
    let target = managed_tools().context("No suitable local tools directory was found")?;
    fs::create_dir_all(&target)?;
    match mode {
        Installation::Standard => standard(&target, out)?,
        Installation::Go => golangci(&target, out)?,
        Installation::Dotnet => dotnet(&target, out)?,
        Installation::Java | Installation::JvmSecurity => jvm(&target, mode, out)?,
    }
    Ok(0)
}

fn standard(target: &Path, out: &mut impl Write) -> Result<()> {
    let modules = target.join("node_modules");
    if modules.join(".bin").is_dir() {
        writeln!(
            out,
            "Managed tools are available in {}",
            modules.join(".bin").display()
        )?;
        return Ok(());
    }
    let staging = tempfile::tempdir_in(target)?;
    let package = json!({
        "name": "slopdetector-tools", "version": VERSION, "private": true,
        "dependencies": {
            "@biomejs/biome": "=2.6.9", "oxlint": "=1.95.0", "knip": "=6.48.0",
            "typescript": "=6.0.3", "expo-doctor": "=1.21.8", "aislop": format!("={UPSTREAM}"),
        }
    });
    fs::write(
        staging.path().join("package.json"),
        serde_json::to_string(&package)?,
    )?;
    let npm = find_executable("npm")
        .context("Install npm to download the JavaScript and Python tools")?;
    let status = Command::new(npm)
        .current_dir(staging.path())
        .args([
            "install",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
            "--loglevel=error",
            "--registry=https://registry.npmjs.org",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()?;
    ensure!(
        status.success(),
        "Dependency installation exited with {status}"
    );
    ensure!(
        staging.path().join("node_modules/.bin").is_dir(),
        "npm did not prepare tool executables"
    );
    promote(
        &staging.path().join("node_modules"),
        &modules,
        &modules.join(".bin"),
    )?;
    writeln!(
        out,
        "Managed tools installed in {}",
        modules.join(".bin").display()
    )?;
    Ok(())
}

fn jvm(root: &Path, mode: Installation, out: &mut impl Write) -> Result<()> {
    let definitions: BTreeMap<String, PinnedTool> =
        serde_json::from_str(if mode == Installation::Java {
            include_str!("../../data/java-tools.json")
        } else {
            include_str!("../../data/java-security-tools.json")
        })?;
    let directory = root.join("java");
    fs::create_dir_all(&directory)?;
    for (name, tool) in definitions {
        let target = directory.join(format!("{name}-{}", tool.version));
        let installed = target.join(&tool.entry);
        if !installed.is_file() {
            let staging = tempfile::tempdir_in(&directory)?;
            let archive = staging.path().join(&tool.asset);
            writeln!(out, "Installing {name} {}", tool.version)?;
            out.flush()?;
            download(&tool.url, &archive)?;
            verify_sha256(&tool.sha256, &archive)?;
            if tool.asset.ends_with(".zip") {
                unpack_zip(staging.path(), &archive)?;
                fs::remove_file(archive)?;
            }
            ensure!(
                staging.path().join(&tool.entry).is_file(),
                "Verified {name} distribution is missing {}",
                tool.entry
            );
            promote(staging.path(), &target, &installed)?;
        }
        writeln!(out, "{name} available at {}", installed.display())?;
    }
    Ok(())
}

fn golangci(root: &Path, out: &mut impl Write) -> Result<()> {
    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        name => name,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        name => name,
    };
    let definitions: BTreeMap<String, GoTool> =
        serde_json::from_str(include_str!("../../data/go-tools.json"))?;
    let platform = format!("{platform}-{arch}");
    let tool = definitions
        .get(&platform)
        .with_context(|| format!("No verified golangci-lint distribution for {platform}"))?;
    let filename = if cfg!(windows) {
        "golangci-lint.exe"
    } else {
        "golangci-lint"
    };
    let directory = root.join("bin");
    fs::create_dir_all(&directory)?;
    let target = directory.join(filename);
    if !target.is_file() {
        let staging = tempfile::tempdir_in(&directory)?;
        let url = format!(
            "https://github.com/golangci/golangci-lint/releases/download/v2.10.1/{}",
            tool.asset
        );
        let archive = staging.path().join(&tool.asset);
        download(&url, &archive)?;
        verify_sha256(&tool.sha256, &archive)?;
        let label = tool
            .asset
            .strip_suffix(if cfg!(windows) { ".zip" } else { ".tar.gz" })
            .context("Unexpected golangci-lint archive extension")?;
        let member = format!("{label}/{filename}");
        if cfg!(windows) {
            unpack_zip(staging.path(), &archive)?;
        } else {
            let tar = find_executable("tar").context("tar is required to unpack golangci-lint")?;
            let status = Command::new(tar)
                .current_dir(staging.path())
                .arg("-xzf")
                .arg(&archive)
                .arg(&member)
                .status()?;
            ensure!(status.success(), "Could not extract {member}");
        }
        let source = staging.path().join(member);
        ensure!(
            source.is_file(),
            "{filename} is missing from the checked archive"
        );
        promote(&source, &target, &target)?;
    }
    writeln!(out, "golangci-lint available at {}", target.display())?;
    Ok(())
}

fn dotnet(root: &Path, out: &mut impl Write) -> Result<()> {
    let definitions: BTreeMap<String, AnalyzerPackage> =
        serde_json::from_str(include_str!("../../data/dotnet-tools.json"))?;
    let directory = root.join("analyzers");
    if !directory.is_dir() {
        let staging = tempfile::tempdir_in(root)?;
        for (name, tool) in definitions {
            let package = tempfile::tempdir_in(root)?;
            let archive = package.path().join(format!("{name}.nupkg"));
            let version = &tool.version;
            let url = format!(
                "https://api.nuget.org/v3-flatcontainer/{name}/{version}/{name}.{version}.nupkg"
            );
            writeln!(out, "Installing {name} {version}")?;
            out.flush()?;
            download(&url, &archive)?;
            let mut sha = Sha512::new();
            io::copy(&mut File::open(&archive)?, &mut sha)?;
            ensure!(
                format!("{:x}", sha.finalize()) == tool.sha512,
                "SHA-512 mismatch for {url}"
            );
            let members = unpack_zip(package.path(), &archive)?;
            let mut assemblies = BTreeMap::new();
            for entry in members.lines() {
                let Some((folder, filename)) = entry.rsplit_once('/') else {
                    continue;
                };
                if folder.starts_with("analyzers/")
                    && folder.ends_with("/cs")
                    && filename.to_ascii_lowercase().ends_with(".dll")
                {
                    assemblies
                        .entry(filename)
                        .and_modify(|previous| *previous = entry.max(*previous))
                        .or_insert(entry);
                }
            }
            ensure!(!assemblies.is_empty(), "No analyzers found in {name}");
            for (file, entry) in assemblies {
                fs::copy(package.path().join(entry), staging.path().join(file))?;
            }
        }
        promote(staging.path(), &directory, &directory)?;
    }
    writeln!(
        out,
        "C# analyzer assemblies available in {}",
        directory.display()
    )?;
    Ok(())
}

fn download(url: &str, archive: &Path) -> Result<()> {
    let curl = find_executable("curl").context("curl is needed to download pinned tools")?;
    let status = Command::new(curl)
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--retry",
            "2",
            "--max-time",
            "180",
            "--output",
        ])
        .arg(archive)
        .arg(url)
        .stdin(Stdio::null())
        .status()?;
    ensure!(status.success(), "Tool download failed: {url}");
    Ok(())
}

fn verify_sha256(hash: &str, archive: &Path) -> Result<()> {
    let mut sha = Sha256::new();
    io::copy(&mut File::open(archive)?, &mut sha)?;
    ensure!(
        format!("{:x}", sha.finalize()) == hash,
        "SHA-256 mismatch for {}",
        archive.display()
    );
    Ok(())
}

fn unpack_zip(directory: &Path, archive: &Path) -> Result<String> {
    let jar = find_executable("jar").context("JDK jar is required to unpack the verified ZIP")?;
    let list = Command::new(&jar)
        .arg("--list")
        .arg("--file")
        .arg(archive)
        .output()?;
    ensure!(list.status.success(), "Could not list archive members");
    let list = std::str::from_utf8(&list.stdout)?;
    ensure!(
        list.lines().all(|member| !member.contains(['\\', ':'])
            && Path::new(member)
                .components()
                .all(|component| matches!(component, Component::Normal(_)))),
        "Tool archive contains a non-relative member"
    );
    let status = Command::new(jar)
        .current_dir(directory)
        .arg("--extract")
        .arg("--file")
        .arg(archive)
        .status()?;
    ensure!(status.success(), "Could not extract the verified archive");
    Ok(list.to_owned())
}

fn promote(staged: &Path, target: &Path, expected: &Path) -> Result<()> {
    match fs::rename(staged, target) {
        Ok(()) => Ok(()),
        Err(_) if expected.exists() => Ok(()),
        Err(error) => {
            Err(error).with_context(|| format!("Installing tools in {}", target.display()))
        }
    }
}
