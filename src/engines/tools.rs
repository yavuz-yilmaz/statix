use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::engines::Context;
use crate::model::{EngineResult, Language, SourceFile};

const ARGUMENT_BUDGET: usize = if cfg!(windows) { 12_000 } else { 96_000 };

#[derive(Clone, Debug)]
pub(crate) struct Tool {
    executable: PathBuf,
    prefix: Vec<OsString>,
}

impl Tool {
    pub(crate) fn available(name: &str) -> Option<Self> {
        if name == "scalafmt"
            && let Some(classpath) = [
                "STATIX_SCALAFMT_CLASSPATH",
                "SLOPDETECTOR_SCALAFMT_CLASSPATH",
                "AISLOP_SCALAFMT_CLASSPATH",
            ]
            .into_iter()
            .find_map(|name| std::env::var_os(name).filter(|value| !value.is_empty()))
        {
            return Some(Self {
                executable: find_executable("java")?,
                prefix: vec!["-cp".into(), classpath, "org.scalafmt.cli.Cli".into()],
            });
        }
        find_executable(name)
            .and_then(Self::from_path)
            .or_else(|| java_tool(name))
    }

    fn from_path(executable: PathBuf) -> Option<Self> {
        executable.is_file().then_some(Self {
            executable,
            prefix: Vec::new(),
        })
    }

    pub(crate) fn command(&self) -> Command {
        let mut command = Command::new(&self.executable);
        command.args(&self.prefix);
        command
    }

    pub(crate) fn run<I, S>(&self, cwd: &Path, args: I, timeout: Duration) -> io::Result<ToolOutput>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut stdout = tempfile::tempfile()?;
        let mut stderr = tempfile::tempfile()?;
        let mut child = self
            .command()
            .args(args)
            .current_dir(cwd)
            .env("NO_COLOR", "1")
            .env("FORCE_COLOR", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout.try_clone()?))
            .stderr(Stdio::from(stderr.try_clone()?))
            .spawn()?;
        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if started.elapsed() < timeout => {
                    let delay = if started.elapsed() < Duration::from_millis(32) {
                        2
                    } else {
                        10
                    };
                    thread::sleep(Duration::from_millis(delay));
                }
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("{} exceeded its time limit", self.executable.display()),
                    ));
                }
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error);
                }
            }
        };
        let collect = |file: &mut std::fs::File| -> io::Result<String> {
            file.seek(SeekFrom::Start(0))?;
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)?;
            Ok(String::from_utf8_lossy(&bytes).into_owned())
        };
        Ok(ToolOutput {
            status,
            stdout: collect(&mut stdout)?,
            stderr: collect(&mut stderr)?,
        })
    }
}

pub(crate) struct ToolOutput {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

impl ToolOutput {
    pub(super) fn json(&self) -> Option<Value> {
        parse_json_report(&self.stdout).or_else(|| parse_json_report(&self.stderr))
    }

    pub(crate) fn output(&self) -> &str {
        if self.stdout.trim().is_empty() {
            &self.stderr
        } else {
            &self.stdout
        }
    }
}

fn parse_json_report(text: &str) -> Option<Value> {
    serde_json::from_str(text).ok().or_else(|| {
        text.lines()
            .find_map(|line| serde_json::from_str(line).ok())
    })
}

fn tools_base() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
        })?;
    base.is_absolute().then_some(base)
}

pub(crate) fn managed_tools() -> Option<PathBuf> {
    Some(
        tools_base()?
            .join("statix/tools")
            .join(crate::report::VERSION),
    )
}

fn managed_tool_dirs() -> impl Iterator<Item = PathBuf> {
    managed_tools()
        .into_iter()
        .chain(
            tools_base().map(|base| base.join("slopdetector/tools").join(crate::report::VERSION)),
        )
        .chain(tools_base().map(|base| base.join("aisloprust/tools").join(crate::report::VERSION)))
}

fn custom_tool_dirs() -> impl Iterator<Item = PathBuf> {
    [
        "STATIX_TOOL_DIR",
        "SLOPDETECTOR_TOOL_DIR",
        "AISLOPRUST_TOOL_DIR",
    ]
    .into_iter()
    .filter_map(std::env::var_os)
    .map(PathBuf::from)
    .filter(|directory| directory.is_absolute())
}

pub(crate) fn find_executable(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    custom_tool_dirs()
        .chain(
            managed_tool_dirs()
                .flat_map(|directory| [directory.join("bin"), directory.join("node_modules/.bin")]),
        )
        .chain(std::env::split_paths(&path))
        .find_map(|directory| {
            if !directory.is_absolute() {
                return None;
            }
            let direct = directory.join(name);
            if is_executable(&direct) {
                return Some(direct);
            }
            if cfg!(windows) {
                for suffix in [".exe", ".cmd", ".bat", ".com"] {
                    let candidate = directory.join(format!("{name}{suffix}"));
                    if is_executable(&candidate) {
                        return Some(candidate);
                    }
                }
            }
            None
        })
}

pub(super) fn dotnet_analyzers() -> Vec<PathBuf> {
    let mut assemblies = managed_tool_dirs()
        .find_map(|path| std::fs::read_dir(path.join("analyzers")).ok())
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
                && path.is_file()
        })
        .collect::<Vec<_>>();
    assemblies.sort();
    assemblies
}

fn java_tool(name: &str) -> Option<Tool> {
    let (version, file, class) = match name {
        "google-java-format" => ("2.0.0", "google-java-format-2.0.0-all-deps.jar", ""),
        "checkstyle" => ("14.4.0", "checkstyle-14.4.0-all.jar", ""),
        "pmd" => (
            "7.29.0",
            "pmd-bin-7.29.0/lib/pmd-cli-7.29.0.jar",
            "net.sourceforge.pmd.cli.PmdCli",
        ),
        "spotbugs" => ("4.10.5", "spotbugs-4.10.5/lib/spotbugs.jar", ""),
        "dependency-check" => (
            "13.0.0",
            "dependency-check/lib/dependency-check-cli-13.0.0.jar",
            "org.owasp.dependencycheck.App",
        ),
        _ => return None,
    };
    let directory = format!("java/{name}-{version}");
    let jar = managed_tool_dirs()
        .map(|root| root.join(&directory).join(file))
        .find(|jar| jar.is_file())?;
    let java = find_executable("java")?;
    let prefix = if class.is_empty() {
        vec!["-jar".into(), jar.into_os_string()]
    } else {
        vec![
            "-cp".into(),
            jar.parent()?.join("*").into_os_string(),
            class.into(),
        ]
    };
    Some(Tool {
        executable: java,
        prefix,
    })
}

pub(super) fn findsecbugs_plugin() -> Option<PathBuf> {
    custom_tool_dirs()
        .map(|dir| dir.join("findsecbugs-plugin.jar"))
        .chain(
            managed_tool_dirs()
                .map(|path| path.join("java/findsecbugs-1.14.0/findsecbugs-plugin-1.14.0.jar")),
        )
        .find(|path| path.is_file())
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub(crate) fn targets(context: &Context<'_>, languages: &[Language]) -> Vec<String> {
    context
        .files
        .iter()
        .filter(|file| languages.contains(&file.language))
        .map(|file| command_target(&file.path))
        .collect()
}

pub(crate) fn command_target(path: &str) -> String {
    if path.starts_with('-') {
        format!("./{path}")
    } else {
        path.to_owned()
    }
}

pub(super) fn path_relative(root: &Path, path: &str) -> Option<String> {
    if path.starts_with('<') && path.ends_with('>') {
        return None;
    }
    let slash_path = path.replace('\\', "/");
    let path = Path::new(&slash_path);
    let path = if path.is_absolute() {
        path.strip_prefix(root).ok()?
    } else {
        path
    };
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(segment) => parts.push(segment.to_str()?),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            _ => return None,
        }
    }
    Some(if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    })
}

pub(crate) fn batches(values: &[String]) -> impl Iterator<Item = &[String]> {
    let mut start = 0;
    std::iter::from_fn(move || {
        if start == values.len() {
            return None;
        }
        let mut next = start;
        let mut bytes = 0;
        while next < values.len() && bytes + values[next].len() < ARGUMENT_BUDGET {
            bytes += values[next].len() + 1;
            next += 1;
        }
        if next == start {
            next += 1;
        }
        let batch = &values[start..next];
        start = next;
        Some(batch)
    })
}

pub(super) fn missing(result: &mut EngineResult, name: &str) {
    if !result.missing_tools.iter().any(|tool| tool == name) {
        result.missing_tools.push(name.into());
    }
}

pub(super) fn finish(mut result: EngineResult, ran: bool, reason: &str) -> EngineResult {
    if !ran {
        result.skipped = true;
        result.skip_reason = Some(reason.into());
    }
    result
}

pub(super) fn enabled(value: &Value, key: &str, fallback: bool) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(fallback)
}

pub(super) fn field<'a>(value: &'a Value, key: &str, fallback: &'a str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or(fallback)
}

pub(super) fn numeric(value: &Value, key: &str) -> usize {
    value
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|n| n.try_into().ok())
        .unwrap_or_default()
}

pub(super) fn is_generated(file: &SourceFile) -> bool {
    let path = file.path.to_ascii_lowercase();
    if path
        .split('/')
        .any(|part| matches!(part, "generated" | "__generated__" | "auto-generated"))
        || path.contains("src-tauri/gen/")
    {
        return true;
    }
    let count = if path.ends_with(".pb.go") { 4096 } else { 512 };
    let header = String::from_utf8_lossy(&file.text.as_bytes()[..file.text.len().min(count)])
        .to_ascii_lowercase();
    [
        "auto-generated",
        "@generated",
        "do not edit",
        "do not modify",
        "is generated",
        "was generated",
        "automatically generated",
        "generated by",
        "autogenerated",
    ]
    .iter()
    .any(|marker| header.contains(marker))
}

pub(super) fn mask_source(source: &str, language: Language, strings: bool) -> String {
    let input = source.as_bytes();
    let mut output = input.to_vec();
    let hash_comments = matches!(language, Language::Python | Language::Php | Language::Ruby);
    let slash_comments = !matches!(language, Language::Python | Language::Ruby);
    let nested_comments = matches!(language, Language::Rust | Language::Scala);
    let javascript = matches!(language, Language::TypeScript | Language::JavaScript);
    let mut i = 0;
    while i < input.len() {
        let remaining = &input[i..];
        if (hash_comments && input[i] == b'#') || (slash_comments && remaining.starts_with(b"//")) {
            let end = remaining
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(input.len(), |offset| i + offset);
            blank(&mut output[i..end]);
            i = end;
            continue;
        }
        if slash_comments && remaining.starts_with(b"/*") {
            let end = block_comment_end(input, i + 2, nested_comments);
            blank(&mut output[i..end]);
            i = end;
            continue;
        }
        if language == Language::Rust
            && matches!(input[i], b'r' | b'b' | b'c')
            && let Some((start, end, stop)) = rust_raw_literal(input, i)
        {
            if strings {
                blank(&mut output[start..end]);
            }
            i = stop;
            continue;
        }
        if javascript
            && input[i] == b'/'
            && regex_can_start(input, i)
            && let Some(end) = regex_end(input, i + 1)
        {
            if strings {
                blank(&mut output[i + 1..end - 1]);
            }
            i = end;
            continue;
        }
        let quote = input[i];
        if !matches!(quote, b'\'' | b'"' | b'`') {
            i += 1;
            continue;
        }
        let triple = matches!(
            language,
            Language::Python | Language::Java | Language::Scala | Language::CSharp
        ) && remaining.starts_with(&[quote, quote, quote]);
        let length = if triple { 3 } else { 1 };
        let verbatim = language == Language::CSharp
            && quote == b'"'
            && (i > 0 && input[i - 1] == b'@' || i > 1 && &input[i - 2..i] == b"@$");
        if quote == b'\''
            && matches!(language, Language::Rust | Language::Scala)
            && !looks_like_char(input, i)
        {
            i += 1;
            continue;
        }
        let (end, next) = quoted_end(input, i + length, quote, length, verbatim);
        if strings {
            blank(&mut output[i + length..end]);
        }
        i = next;
    }
    String::from_utf8(output).expect("masking only replaces whole byte ranges")
}

fn blank(bytes: &mut [u8]) {
    for byte in bytes {
        if *byte != b'\n' && *byte != b'\r' {
            *byte = b' ';
        }
    }
}

fn block_comment_end(input: &[u8], mut i: usize, nested: bool) -> usize {
    let mut depth = 1;
    while i + 1 < input.len() {
        if nested && &input[i..i + 2] == b"/*" {
            depth += 1;
            i += 2;
        } else if &input[i..i + 2] == b"*/" {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return i;
            }
        } else {
            i += 1;
        }
    }
    input.len()
}

fn regex_can_start(input: &[u8], index: usize) -> bool {
    let Some(previous) = input[..index]
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
    else {
        return true;
    };
    let byte = input[previous];
    if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') {
        let start = input[..previous]
            .iter()
            .rposition(|byte| !byte.is_ascii_alphanumeric() && !matches!(byte, b'_' | b'$'))
            .map_or(0, |p| p + 1);
        return matches!(
            &input[start..=previous],
            b"return"
                | b"typeof"
                | b"instanceof"
                | b"in"
                | b"of"
                | b"new"
                | b"delete"
                | b"void"
                | b"do"
                | b"else"
                | b"yield"
                | b"await"
                | b"case"
                | b"throw"
        );
    }
    !matches!(byte, b')' | b']' | b'}' | b'"' | b'\'' | b'`')
}

fn regex_end(input: &[u8], mut i: usize) -> Option<usize> {
    let mut class = false;
    while i < input.len() {
        match input[i] {
            b'\\' => i += 1,
            b'\n' => return None,
            b'[' => class = true,
            b']' => class = false,
            b'/' if !class => return Some(i + 1),
            _ => {}
        }
        i += 1;
    }
    None
}

fn raw_string_prefix(input: &[u8], start: usize) -> Option<(usize, usize)> {
    let mut i = start;
    if matches!(input.get(i), Some(b'b' | b'c')) {
        i += 1;
    }
    if input.get(i) != Some(&b'r') {
        return None;
    }
    i += 1;
    let before_hash = i;
    while input.get(i) == Some(&b'#') {
        i += 1;
    }
    if input.get(i) != Some(&b'"') {
        return None;
    }
    Some((i + 1, i - before_hash))
}

fn rust_raw_literal(input: &[u8], start: usize) -> Option<(usize, usize, usize)> {
    let (body, hashes) = raw_string_prefix(input, start)?;
    let mut i = body;
    while i < input.len() {
        if input[i] == b'"'
            && input
                .get(i + 1..i + 1 + hashes)
                .is_some_and(|tail| tail.iter().all(|byte| *byte == b'#'))
        {
            return Some((body, i, i + 1 + hashes));
        }
        i += 1;
    }
    Some((body, input.len(), input.len()))
}

fn looks_like_char(input: &[u8], i: usize) -> bool {
    let remainder = &input[i + 1..];
    if remainder.first() == Some(&b'\\') {
        return true;
    }
    let first = remainder
        .iter()
        .position(|byte| *byte == b'\'' || byte.is_ascii_whitespace());
    first.is_some_and(|pos| {
        pos > 0
            && remainder[pos] == b'\''
            && std::str::from_utf8(&remainder[..pos]).is_ok_and(|text| text.chars().count() == 1)
    })
}

fn quoted_end(
    input: &[u8],
    mut i: usize,
    quote: u8,
    length: usize,
    verbatim: bool,
) -> (usize, usize) {
    while i < input.len() {
        if (!verbatim && input[i] == b'\\')
            || (verbatim && input.get(i..i + 2) == Some(&[quote, quote]))
        {
            i += 2;
        } else if input
            .get(i..i + length)
            .is_some_and(|run| run.iter().all(|byte| *byte == quote))
        {
            return (i, i + length);
        } else if input[i] == b'\n' && length == 1 && !verbatim && quote == b'\'' {
            return (i, i);
        } else {
            i += 1;
        }
    }
    (input.len(), input.len())
}

fn trusted_project_venv(context: &Context<'_>) -> Option<Tool> {
    let executable = if cfg!(windows) {
        ("Scripts", "ruff.exe")
    } else {
        ("bin", "ruff")
    };
    for directory in [".venv", "venv"] {
        let venv = context.root.join(directory);
        let bin = venv.join(executable.0);
        let ruff = bin.join(executable.1);
        if !is_executable(&ruff)
            || venv.join(".git").exists()
            || [&venv, &bin, &ruff].iter().any(|path| {
                !path
                    .symlink_metadata()
                    .is_ok_and(|metadata| !metadata.is_symlink())
            })
        {
            continue;
        }
        let Some(git) = Tool::available("git") else {
            continue;
        };
        let tracked = git.run(
            context.root,
            ["ls-files", "--stage", "--", directory],
            Duration::from_secs(3),
        );
        if tracked.is_ok_and(|reply| reply.status.success() && reply.stdout.trim().is_empty()) {
            return Tool::from_path(ruff);
        }
    }
    None
}

fn packaged_python_engine() -> Option<Tool> {
    let installed = Tool::available("aislop-python");
    if installed.is_some() {
        return installed;
    }
    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    let platform = format!("{platform}-{arch}");
    let filename = if cfg!(windows) {
        "aislop-python.exe"
    } else {
        "aislop-python"
    };
    let own_exe = std::env::current_exe().ok();
    custom_tool_dirs()
        .chain(managed_tool_dirs().map(|directory| directory.join("node_modules/aislop")))
        .chain(
            own_exe
                .as_deref()
                .into_iter()
                .flat_map(|exe| exe.ancestors().skip(1).take(4))
                .map(Path::to_path_buf),
        )
        .filter(|root| root.is_absolute())
        .flat_map(|root| {
            [
                root.join(filename),
                root.join("tools/python").join(&platform).join(filename),
            ]
        })
        .find(|path| is_executable(path))
        .and_then(Tool::from_path)
}

pub(crate) fn ruff(context: &Context<'_>) -> Option<Tool> {
    match context.config.lint.ruff.as_str() {
        "project" => trusted_project_venv(context).or_else(|| Tool::available("ruff")),
        "packaged" | "bundled" => packaged_python_engine(),
        "auto" | "" => packaged_python_engine().or_else(|| Tool::available("ruff")),
        other => {
            let path = PathBuf::from(other);
            if path.is_absolute() && is_executable(&path) {
                Tool::from_path(path)
            } else {
                Tool::available(other)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_tool_output_with_relative_or_absolute_paths() {
        let root = Path::new("/scan");
        assert_eq!(
            path_relative(root, "/scan/src/a.ts").as_deref(),
            Some("src/a.ts")
        );
        assert_eq!(
            path_relative(root, "./src\\a.ts").as_deref(),
            Some("src/a.ts")
        );
        assert_eq!(path_relative(root, "../other/a.ts"), None);
        assert_eq!(path_relative(root, "/untrusted/outside"), None);
    }

    #[test]
    fn parses_compact_and_pretty_report_with_plain_text() {
        let examples = ["note\n{\"tests\": []}\n", "{\n  \"tests\": []\n}\n"];
        assert!(
            examples
                .iter()
                .all(|text| parse_json_report(text).unwrap()["tests"].is_array())
        );
    }
}
