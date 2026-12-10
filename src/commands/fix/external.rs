use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};

use crate::engines::Context as EngineContext;
use crate::engines::format::java_style;
use crate::engines::tools::{Tool, ruff};
use crate::model::{Language, SourceFile};

const FORMAT_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_SOURCE_OUTPUT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_CHECK_OUTPUT_BYTES: i64 = 8_000;

struct Invocation {
    tool: &'static str,
    args: Vec<String>,
}

impl Invocation {
    fn new(tool: &'static str, args: &[&str]) -> Self {
        Self {
            tool,
            args: args.iter().map(|arg| (*arg).into()).collect(),
        }
    }

    fn filter(&self, context: &EngineContext<'_>, text: &str) -> Result<Option<String>> {
        let tool = if self.tool == "ruff" {
            ruff(context)
        } else {
            Tool::available(self.tool)
        };
        let Some(tool) = tool else {
            return Ok(None);
        };
        let mut command = tool.command();
        command.args(&self.args);
        let (status, mut stdout, stderr) =
            run(command, context.root, Some(text.as_bytes()), FORMAT_TIMEOUT)
                .with_context(|| format!("Run {}", self.tool))?;
        if !status.success() {
            bail!("{} reported {}\n{}", self.tool, status, tail(stderr)?);
        }
        ensure!(
            stdout.metadata()?.len() <= MAX_SOURCE_OUTPUT_BYTES,
            "Formatter output too large"
        );
        let mut output = String::new();
        stdout
            .read_to_string(&mut output)
            .context("Formatter returned non-UTF-8 data")?;
        ensure!(
            text.trim().is_empty() || !output.trim().is_empty(),
            "{} returned empty output",
            self.tool
        );
        Ok(Some(output))
    }
}

pub(super) fn format(
    context: &EngineContext<'_>,
    source: &SourceFile,
    text: &str,
    safe: bool,
) -> Result<Option<String>> {
    let root = context.root;
    let path = source.path.as_str();
    let invocation = match source.language {
        Language::JavaScript | Language::TypeScript => {
            let mut invocation = Invocation::new("biome", &["format"]);
            if !["biome.json", "biome.jsonc"]
                .iter()
                .any(|name| root.join(name).is_file())
            {
                invocation.args.push("--line-width=120".into());
            }
            invocation.args.push(format!("--stdin-file-path={path}"));
            invocation
        }
        Language::Python => Invocation::new("ruff", &["format", "--stdin-filename", path, "-"]),
        Language::Go => Invocation::new("gofmt", &[]),
        Language::Rust => Invocation::new(
            "rustfmt",
            &["--emit", "stdout", "--edition", rust_edition(root, path)],
        ),
        Language::Ruby if !safe => return rubocop(root, source, text, true),
        Language::Php if !safe => {
            let Some(tool) = Tool::available("php-cs-fixer") else {
                return Ok(None);
            };
            let config = [".php-cs-fixer.php", ".php-cs-fixer.dist.php"]
                .iter()
                .map(|name| root.join(name))
                .find(|path| path.is_file());
            let mut args = vec![
                "fix".into(),
                "--path-mode=override".into(),
                "--using-cache=no".into(),
                "--no-interaction".into(),
            ];
            if let Some(config) = config {
                args.push(format!("--config={}", config.display()).into());
            }
            return fix_temporary(&tool, root, source, text, args, &[0], "PHP CS Fixer");
        }
        Language::Cpp if root.join(".clang-format").is_file() => {
            let filename = format!("--assume-filename={path}");
            Invocation::new("clang-format", &["--fallback-style=none", &filename])
        }
        Language::Java => {
            let Some(uses_aosp) = java_style(root) else {
                return Ok(None);
            };
            let args = if uses_aosp {
                &["--aosp", "-"][..]
            } else {
                &["-"][..]
            };
            Invocation::new("google-java-format", args)
        }
        Language::Scala if root.join(".scalafmt.conf").is_file() => Invocation::new(
            "scalafmt",
            &["--non-interactive", "--stdin", "--assume-filename", path],
        ),
        _ => return Ok(None),
    };
    invocation.filter(context, text)
}

fn rust_edition(root: &Path, path: &str) -> &'static str {
    let destination = root.join(path);
    for ancestor in destination
        .ancestors()
        .skip(1)
        .take_while(|ancestor| ancestor.starts_with(root))
    {
        let Ok(raw) = fs::read_to_string(ancestor.join("Cargo.toml")) else {
            continue;
        };
        let Ok(data) = toml::from_str::<toml::Value>(&raw) else {
            continue;
        };
        let edition = data
            .get("package")
            .and_then(|p| p.get("edition"))
            .and_then(toml::Value::as_str)
            .or_else(|| {
                data.get("workspace")
                    .and_then(|w| w.get("package"))
                    .and_then(|p| p.get("edition"))
                    .and_then(toml::Value::as_str)
            });
        if let Some(edition) = edition {
            return match edition {
                "2015" => "2015",
                "2018" => "2018",
                "2024" => "2024",
                _ => "2021",
            };
        }
    }
    "2021"
}

pub(super) fn lint(
    context: &EngineContext<'_>,
    source: &SourceFile,
    text: &str,
    force: bool,
) -> Result<Option<String>> {
    let root = context.root;
    match source.language {
        Language::Python => {
            let mut args = vec![
                "check",
                "--fix-only",
                "--quiet",
                "--stdin-filename",
                &source.path,
                "-",
            ];
            if force {
                args.insert(1, "--unsafe-fixes");
            }
            Invocation::new("ruff", &args).filter(context, text)
        }
        Language::JavaScript | Language::TypeScript => {
            let Some(tool) = Tool::available("oxlint") else {
                return Ok(None);
            };
            let directory = root.join(".oxlintrc.json");
            let mut args = vec![
                "--fix".into(),
                "--no-ignore".into(),
                "--disable-nested-config".into(),
            ];
            if directory.is_file() {
                args.extend(["-c".into(), directory]);
            }
            if force {
                args.push("--fix-suggestions".into());
            }
            fix_temporary(&tool, root, source, text, args, &[0, 1], "Oxlint")
        }
        Language::Ruby => rubocop(root, source, text, false),
        _ => Ok(None),
    }
}

fn rubocop(root: &Path, source: &SourceFile, text: &str, layout: bool) -> Result<Option<String>> {
    let Some(tool) = Tool::available("rubocop") else {
        return Ok(None);
    };
    let select = if layout { "--only" } else { "--except" };
    let mut args = vec![
        "--auto-correct".into(),
        select.into(),
        "Layout".into(),
        "--cache".into(),
        "false".into(),
        "--force-exclusion".into(),
    ];
    let config = root.join(".rubocop.yml");
    if config.is_file() {
        args.extend(["--config".into(), config]);
    }
    fix_temporary(&tool, root, source, text, args, &[0, 1], "RuboCop")
}

fn fix_temporary(
    tool: &Tool,
    root: &Path,
    source: &SourceFile,
    text: &str,
    mut args: Vec<PathBuf>,
    exit_codes: &[i32],
    name: &str,
) -> Result<Option<String>> {
    let sandbox = tempfile::tempdir()?;
    let target = sandbox.path().join(&source.path);
    let parent = target.parent().context("Formatter target has no parent")?;
    fs::create_dir_all(parent)?;
    fs::write(&target, text)?;
    args.push(target.clone());
    let result = tool.run(root, &args, FORMAT_TIMEOUT)?;
    ensure!(
        result
            .status
            .code()
            .is_some_and(|code| exit_codes.contains(&code)),
        "{name} failed: {}",
        result.output()
    );
    Ok(Some(fs::read_to_string(target)?))
}

pub(super) fn run_check(root: &Path, script: &str, timeout: Duration) -> Result<(i32, String)> {
    let mut command = if cfg!(windows) {
        Command::new("cmd.exe")
    } else {
        Command::new("/bin/sh")
    };
    if cfg!(windows) {
        command.args(["/d", "/s", "/c"]);
    } else {
        command.arg("-c");
    }
    command.arg(script);
    let (result, stdout, stderr) = run(command, root, None, timeout)?;
    let messages = [tail(stdout)?, tail(stderr)?].join("\n");
    Ok((result.code().unwrap_or(1), messages.trim().to_owned()))
}

pub(super) fn run(
    mut command: Command,
    root: &Path,
    input: Option<&[u8]>,
    timeout: Duration,
) -> Result<(ExitStatus, File, File)> {
    let mut stdin = tempfile::tempfile()?;
    if let Some(input) = input {
        stdin.write_all(input)?;
        stdin.rewind()?;
    }
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    command
        .current_dir(root)
        .env("NO_COLOR", "1")
        .env("FORCE_COLOR", "0")
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::from(stdout.try_clone()?))
        .stderr(Stdio::from(stderr.try_clone()?));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn()?;
    let start = Instant::now();
    let result = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() >= timeout {
            #[cfg(unix)]
            {
                let _ = Command::new("kill")
                    .args(["-KILL", "--", &format!("-{}", child.id())])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            let _ = child.kill();
            let _ = child.wait();
            bail!(
                "Command exceeded {} ms: {:?}",
                timeout.as_millis(),
                command.get_program()
            );
        }
        thread::sleep(Duration::from_millis(5));
    };
    stdout.rewind()?;
    stderr.rewind()?;
    Ok((result, stdout, stderr))
}

pub(super) fn tail(mut file: File) -> Result<String> {
    let length = file.metadata()?.len() as i64;
    file.seek(SeekFrom::Start(
        length.saturating_sub(MAX_CHECK_OUTPUT_BYTES).max(0) as u64,
    ))?;
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    Ok(String::from_utf8_lossy(&data).into_owned())
}
