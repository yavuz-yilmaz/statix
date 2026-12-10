use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::agent;
use super::hooks::atomic;

const TOKEN: &str = "SLOPDETECTOR_BACKGROUND_ID";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    id: String,
    kind: String,
    pid: u32,
    started_at: String,
    log: PathBuf,
}

pub fn start(
    directory: &Path,
    kind: &str,
    args: Vec<OsString>,
    out: &mut impl Write,
) -> Result<i32> {
    let root = agent::root(directory)?;
    agent::allow_state(&root)?;
    let dir = store(&root, kind);
    fs::create_dir_all(&dir)?;
    let id = agent::local_id(kind);
    let log = dir.join(format!("{id}.log"));
    let file = OpenOptions::new().create_new(true).write(true).open(&log)?;
    let mut launch = Command::new(std::env::current_exe()?);
    launch
        .current_dir(std::env::current_dir()?)
        .env(TOKEN, &id)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(file.try_clone()?))
        .stderr(Stdio::from(file));
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        launch.process_group(0);
    }
    let child = launch.spawn()?;
    let record = Record {
        id,
        kind: kind.to_owned(),
        pid: child.id(),
        started_at: Utc::now().to_rfc3339(),
        log,
    };
    let path = dir.join(format!("{}.json", record.id));
    atomic(&path, &serde_json::to_vec_pretty(&record)?)?;
    writeln!(
        out,
        "{}  PID {}  log {}",
        record.id,
        record.pid,
        record.log.display()
    )?;
    // The restarted command owns the session and can continue after this process exits.
    drop(child);
    Ok(0)
}

fn store(root: &Path, kind: &str) -> PathBuf {
    agent::state_dir(root).join("background").join(kind)
}

pub fn child_id() -> Option<String> {
    std::env::var(TOKEN).ok().filter(|id| agent::valid_id(id))
}

fn active(record: &Record) -> bool {
    if cfg!(target_os = "linux") {
        let marker = format!("{TOKEN}={}", record.id);
        let process = PathBuf::from(format!("/proc/{}", record.pid));
        let executable = std::env::current_exe()
            .ok()
            .and_then(|path| path.canonicalize().ok());
        let child_exe = process.join("exe").canonicalize().ok();
        return executable.is_some()
            && executable == child_exe
            && fs::read(process.join("environ")).ok().is_some_and(|bytes| {
                bytes
                    .split(|byte| *byte == 0)
                    .any(|value| value == marker.as_bytes())
            });
    }
    false
}

fn records(root: &Path, kind: &str) -> Result<Vec<PathBuf>> {
    let dir = store(root, kind);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut files = fs::read_dir(dir)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|file| file.extension().is_some_and(|ext| ext == "json"))
        .collect::<Vec<_>>();
    files.sort_unstable_by(|a, b| b.cmp(a));
    Ok(files)
}

fn record(root: &Path, kind: &str, id: Option<&str>) -> Result<Record> {
    let path = if let Some(id) = id {
        ensure!(agent::valid_id(id), "Invalid background id");
        store(root, kind).join(format!("{id}.json"))
    } else {
        records(root, kind)?
            .into_iter()
            .next()
            .context("No background processes recorded")?
    };
    let record: Record = serde_json::from_reader(File::open(&path)?)?;
    ensure!(
        record.kind == kind
            && record.pid > 1
            && path.file_stem().and_then(|value| value.to_str()) == Some(record.id.as_str()),
        "Invalid background process record"
    );
    Ok(record)
}

pub fn list(directory: &Path, kind: &str, limit: usize, out: &mut impl Write) -> Result<i32> {
    let root = agent::root(directory)?;
    for item in records(&root, kind)?.into_iter().take(limit) {
        let record: Record = serde_json::from_reader(File::open(item)?)?;
        let status = if active(&record) {
            "running"
        } else {
            "inactive"
        };
        writeln!(out, "{}  {}  PID {}", record.id, status, record.pid)?;
    }
    Ok(0)
}

pub fn show(directory: &Path, kind: &str, id: Option<&str>, out: &mut impl Write) -> Result<i32> {
    let root = agent::root(directory)?;
    let item = record(&root, kind, id)?;
    let history =
        fs::read_to_string(store(&root, kind).join(format!("{}.log", item.id))).unwrap_or_default();
    let output: Vec<_> = history
        .lines()
        .rev()
        .take(15)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    writeln!(
        out,
        "{}",
        serde_json::to_string_pretty(&json!({
            "process": item, "running": active(&item), "latestOutput": output,
        }))?
    )?;
    Ok(0)
}

pub fn stop(
    directory: &Path,
    kind: &str,
    id: Option<&str>,
    force: bool,
    out: &mut impl Write,
) -> Result<i32> {
    ensure!(
        cfg!(target_os = "linux"),
        "Background process termination is supported on Linux"
    );
    let root = agent::root(directory)?;
    let item = record(&root, kind, id)?;
    ensure!(active(&item), "No matching live process for {}", item.id);
    let signal = if force { "-KILL" } else { "-TERM" };
    let status = Command::new("kill")
        .args([signal, "--", &format!("-{}", item.pid)])
        .status()?;
    ensure!(status.success(), "Failed to signal {}", item.id);
    writeln!(out, "Sent {signal} to {}", item.id)?;
    Ok(0)
}
