use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::Value;

use super::{lint, severity};
use crate::discovery::ignore_matchers;
use crate::engines::Context;
use crate::engines::tools::{
    Tool, batches, command_target, dotnet_analyzers, field, numeric, path_relative, targets,
};
use crate::model::{Diagnostic, Language, Severity};

const SHORT: Duration = Duration::from_secs(60);
const LONG: Duration = Duration::from_secs(120);
const ANALYSIS: Duration = Duration::from_secs(180);
static CHECKSTYLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\[(ERROR|WARN|INFO)\]\s+(.+?):(\d+)(?::(\d+))?:\s+(.*?)(?:\s+\[(\w+)\])?$")
        .unwrap()
});
static CLANG_TIDY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(.+?):(\d+):(\d+):\s+(warning|error):\s+(.*?)\s+\[([A-Za-z0-9_.,-]+)\]\s*$")
        .unwrap()
});
static CPP_ERROR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<error\b[^>]*>.*?</error>").unwrap());
static CPP_LOCATION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<location\b[^>]*>").unwrap());
static ATTR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"([A-Za-z_][\w-]*)\s*=\s*"([^"]*)""#).unwrap());
static JB_TYPE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<IssueType\b[^>]*>").unwrap());
static JB_ISSUE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<Issue\b[^>]*>").unwrap());
static ROSLYN_DIAGNOSTIC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<Diagnostic\b[^>]*\bId="([^"]+)"[^>]*>.*?</Diagnostic>"#).unwrap()
});
static ROSLYN_FILE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<FilePath>(.*?)</FilePath>").unwrap());
static ROSLYN_MESSAGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<Message>(.*?)</Message>").unwrap());
static ROSLYN_LOCATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<Location\b[^>]*>").unwrap());
static KEBAB: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([a-z0-9])([A-Z])").unwrap());

pub(super) fn go(context: &Context<'_>, tool: &Tool) -> io::Result<Vec<Diagnostic>> {
    let v2 = [
        "run",
        "--issues-exit-code=1",
        "--output.json.path=stdout",
        "--output.text.path=stderr",
        "--show-stats=false",
        "./...",
    ];
    let mut report = tool.run(context.root, v2, LONG)?;
    if !report.status.success() && report.stderr.contains("unknown flag: --output.json.path") {
        report = tool.run(
            context.root,
            ["run", "--issues-exit-code=1", "--out-format=json", "./..."],
            LONG,
        )?;
    }
    let output = report
        .json()
        .filter(|data| data.get("Issues").is_some())
        .ok_or_else(|| {
            let detail = report.stderr.lines().take(2).collect::<Vec<_>>().join(" ");
            io::Error::other(
                format!("golangci-lint report is missing Issues {detail}")
                    .trim()
                    .to_owned(),
            )
        })?;
    Ok(output["Issues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|issue| {
            let position = &issue["Pos"];
            let path = path_relative(context.root, position["Filename"].as_str()?)?;
            Some(lint(
                format!("go/{}", field(issue, "FromLinter", "unknown")),
                Severity::Warning,
                path,
                numeric(position, "Line"),
                numeric(position, "Column"),
                field(issue, "Text", ""),
                "",
                "Go Lint",
                false,
            ))
        })
        .collect())
}

pub(super) fn clippy(context: &Context<'_>, tool: &Tool) -> Vec<Diagnostic> {
    let allowed: HashSet<_> = context
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    let Ok(result) = tool.run(
        context.root,
        ["clippy", "--message-format=json", "--quiet"],
        LONG,
    ) else {
        return Vec::new();
    };
    result
        .stdout
        .lines()
        .filter_map(|line| {
            let entry: Value = serde_json::from_str(line).ok()?;
            if entry["reason"] != "compiler-message" {
                return None;
            }
            let message = &entry["message"];
            let span = &message["spans"][0];
            let path = path_relative(context.root, span["file_name"].as_str()?)?;
            if !allowed.contains(path.as_str()) {
                return None;
            }
            Some(lint(
                format!("clippy/{}", field(&message["code"], "code", "unknown")),
                severity(field(message, "level", "")),
                path,
                numeric(span, "line_start"),
                numeric(span, "column_start"),
                field(message, "message", ""),
                field(&message["children"][0], "message", ""),
                "Rust Lint",
                false,
            ))
        })
        .collect()
}

pub(super) fn rubocop(context: &Context<'_>, tool: &Tool) -> Vec<Diagnostic> {
    let allowed: HashSet<_> = context
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    let Ok(result) = tool.run(
        context.root,
        ["--format", "json", "--except", "Layout"],
        SHORT,
    ) else {
        return Vec::new();
    };
    let Some(report) = result.json() else {
        return Vec::new();
    };
    let mut findings = Vec::new();
    for file in report["files"].as_array().into_iter().flatten() {
        let Some(path) = file["path"]
            .as_str()
            .and_then(|path| path_relative(context.root, path))
        else {
            continue;
        };
        if !allowed.contains(path.as_str()) {
            continue;
        }
        for issue in file["offenses"].as_array().into_iter().flatten() {
            let category = match field(issue, "severity", "") {
                "error" | "fatal" => Severity::Error,
                _ => Severity::Warning,
            };
            findings.push(lint(
                format!("rubocop/{}", field(issue, "cop_name", "unknown")),
                category,
                &path,
                numeric(&issue["location"], "start_line"),
                numeric(&issue["location"], "start_column"),
                field(issue, "message", ""),
                "",
                "Ruby Lint",
                issue["correctable"].as_bool().unwrap_or_default(),
            ));
        }
    }
    findings
}

const CHECKSTYLE_FILES: &[&str] = &[
    "checkstyle.xml",
    ".checkstyle.xml",
    "config/checkstyle/checkstyle.xml",
    "config/checkstyle.xml",
];
const PMD_FILES: &[&str] = &[
    "pmd.xml",
    "pmd-ruleset.xml",
    "ruleset.xml",
    "config/pmd/ruleset.xml",
    "config/pmd/pmd.xml",
];
const PMD_RULES: &[&str] = &[
    "bestpractices.xml/UnusedPrivateField",
    "bestpractices.xml/UnusedPrivateMethod",
    "bestpractices.xml/UnusedLocalVariable",
    "bestpractices.xml/AvoidPrintStackTrace",
    "bestpractices.xml/PreserveStackTrace",
    "errorprone.xml/UseEqualsToCompareStrings",
    "errorprone.xml/EqualsNull",
    "errorprone.xml/BrokenNullCheck",
    "errorprone.xml/MisplacedNullCheck",
    "errorprone.xml/ReturnFromFinallyBlock",
    "errorprone.xml/AvoidCatchingNPE",
    "errorprone.xml/CloseResource",
    "multithreading.xml/DoubleCheckedLocking",
    "security.xml/HardCodedCryptoKey",
    "security.xml/InsecureCryptoIv",
];

pub(super) fn checkstyle_config(root: &Path) -> Option<&'static str> {
    CHECKSTYLE_FILES
        .iter()
        .copied()
        .find(|name| root.join(name).is_file())
}

fn java_failure(tool: &str, path: &str, message: impl AsRef<str>) -> Diagnostic {
    lint(
        format!("{tool}/failed"),
        Severity::Error,
        path,
        0,
        0,
        format!("{tool} failed: {}", message.as_ref().trim()),
        "Check the tool and project configuration. Bundled tools: slopdetector tools --java (requires JDK 21+)",
        "Java Lint",
        false,
    )
}

pub(super) fn pmd(context: &Context<'_>, tool: &Tool) -> Vec<Diagnostic> {
    let files = targets(context, &[Language::Java]);
    let Some(first) = files.first() else {
        return Vec::new();
    };
    let script = || -> io::Result<Value> {
        let mut list = tempfile::NamedTempFile::new()?;
        write!(list, "{}", files.join("\n"))?;
        let rules = PMD_FILES
            .iter()
            .find(|path| context.root.join(path).is_file())
            .map_or_else(
                || {
                    PMD_RULES
                        .iter()
                        .map(|rule| format!("category/java/{rule}"))
                        .collect::<Vec<_>>()
                        .join(",")
                },
                |name| (*name).into(),
            );
        let reply = tool.run(
            context.root,
            [
                "check",
                "--no-cache",
                "--no-progress",
                "-f",
                "json",
                "-R",
                &rules,
                "--file-list",
                &list.path().to_string_lossy(),
            ],
            ANALYSIS,
        )?;
        if !matches!(reply.status.code(), Some(0 | 4)) {
            return Err(io::Error::other(if reply.stderr.trim().is_empty() {
                format!("Exit code {}", reply.status)
            } else {
                reply.stderr
            }));
        }
        reply
            .json()
            .ok_or_else(|| io::Error::other("PMD output could not be read"))
    };
    let report = match script() {
        Ok(report) => report,
        Err(error) => return vec![java_failure("pmd", first, error.to_string())],
    };
    let mut findings = Vec::new();
    for file in report["files"].as_array().into_iter().flatten() {
        let Some(path) = file["filename"]
            .as_str()
            .and_then(|path| path_relative(context.root, path))
        else {
            continue;
        };
        for issue in file["violations"].as_array().into_iter().flatten() {
            let code = field(issue, "rule", "unknown");
            let level = if issue["priority"]
                .as_u64()
                .is_some_and(|priority| priority <= 2)
            {
                Severity::Error
            } else {
                Severity::Warning
            };
            findings.push(lint(
                format!("pmd/{code}"),
                level,
                &path,
                numeric(issue, "beginline"),
                numeric(issue, "begincolumn"),
                field(issue, "description", ""),
                format!("PMD {} rule {code}", field(issue, "ruleset", "")),
                "Java Lint",
                false,
            ));
        }
    }
    findings
}

pub(super) fn checkstyle(context: &Context<'_>, tool: &Tool, config: &str) -> Vec<Diagnostic> {
    let files = targets(context, &[Language::Java]);
    let mut findings = Vec::new();
    for batch in batches(&files) {
        let args = ["-c", config]
            .into_iter()
            .chain(batch.iter().map(String::as_str));
        match tool.run(context.root, args, ANALYSIS) {
            Ok(reply) => {
                let previous = findings.len();
                for line in reply.stdout.lines().chain(reply.stderr.lines()) {
                    let Some(capture) = CHECKSTYLE.captures(line.trim()) else {
                        continue;
                    };
                    if &capture[1] == "INFO" {
                        continue;
                    }
                    let Some(path) = path_relative(context.root, &capture[2]) else {
                        continue;
                    };
                    findings.push(lint(
                        format!(
                            "checkstyle/{}",
                            capture.get(6).map_or("Checkstyle", |id| id.as_str())
                        ),
                        severity(&capture[1]),
                        path,
                        capture[3].parse().unwrap_or_default(),
                        capture
                            .get(4)
                            .and_then(|item| item.as_str().parse().ok())
                            .unwrap_or_default(),
                        &capture[5],
                        "Checkstyle finding from the project's configuration",
                        "Java Lint",
                        false,
                    ));
                }
                if !reply.status.success() && findings.len() == previous {
                    findings.push(java_failure("checkstyle", &batch[0], reply.output()));
                }
            }
            Err(error) => findings.push(java_failure("checkstyle", &batch[0], error.to_string())),
        }
    }
    findings
}

fn attrs(tag: &str) -> BTreeMap<&str, &str> {
    ATTR.captures_iter(tag)
        .filter_map(|item| Some((item.get(1)?.as_str(), item.get(2)?.as_str())))
        .collect()
}

fn decode(text: &str) -> String {
    text.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn cppcheck_args(files: &[String], enable: &str) -> Vec<String> {
    let arg = format!("--enable={enable}");
    let jobs = std::thread::available_parallelism()
        .map_or(1, |count| count.get().saturating_sub(2).max(1));
    let jobs = format!("-j{jobs}");
    let mut args = [
        "--xml",
        "--xml-version=2",
        "--quiet",
        "--inline-suppr",
        &arg,
        "--suppress=syntaxError",
        "--suppress=unknownMacro",
        "--suppress=internalAstError",
        "--suppress=internalError",
    ]
    .map(str::to_owned)
    .to_vec();
    if files
        .iter()
        .filter_map(|path| path.rsplit('.').next())
        .any(|ext| matches!(ext, "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx"))
    {
        args.push("--language=c++".into());
    }
    if !enable
        .split(',')
        .map(str::trim)
        .any(|rule| matches!(rule, "all" | "unusedFunction"))
    {
        args.push(jobs);
    }
    args
}

pub(super) fn cppcheck(context: &Context<'_>, tool: &Tool) -> Vec<Diagnostic> {
    let files = targets(context, &[Language::Cpp]);
    let cpp: &Value = &context.config.lint.cpp;
    let enable = field(cpp, "cppcheckEnable", "warning,performance,portability");
    let args = cppcheck_args(&files, enable);
    let mut findings = Vec::new();
    for batch in batches(&files) {
        let arguments = args
            .iter()
            .map(String::as_str)
            .chain(batch.iter().map(String::as_str));
        let Ok(reply) = tool.run(context.root, arguments, ANALYSIS) else {
            continue;
        };
        for item in CPP_ERROR.find_iter(&reply.stderr) {
            let text = item.as_str();
            let Some(tag) = text.split('>').next() else {
                continue;
            };
            let issue = attrs(tag);
            let Some(level) = issue.get("severity").filter(|level| {
                matches!(
                    **level,
                    "error" | "warning" | "performance" | "portability" | "style"
                )
            }) else {
                continue;
            };
            let Some(loc) = CPP_LOCATION
                .find(text)
                .map(|location| attrs(location.as_str()))
            else {
                continue;
            };
            let Some(path) = loc
                .get("file")
                .and_then(|path| path_relative(context.root, &decode(path)))
            else {
                continue;
            };
            findings.push(lint(
                format!("cppcheck/{}", issue.get("id").unwrap_or(&"unknown")),
                severity(level),
                path,
                loc.get("line")
                    .and_then(|line| line.parse().ok())
                    .unwrap_or(1),
                loc.get("column")
                    .and_then(|col| col.parse().ok())
                    .unwrap_or(1),
                decode(issue.get("msg").unwrap_or(&"")),
                "",
                "C++ Lint",
                false,
            ));
        }
    }
    findings
}

pub(super) fn compile_commands_dir(context: &Context<'_>) -> Option<PathBuf> {
    [
        "",
        "build",
        "cmake-build-debug",
        "cmake-build-release",
        "out",
        "_build",
    ]
    .into_iter()
    .map(|name| context.root.join(name))
    .find(|path| path.join("compile_commands.json").is_file())
    .or_else(|| {
        context
            .project_candidates
            .iter()
            .filter(|path| path.ends_with("compile_commands.json"))
            .map(|path| context.root.join(path))
            .find(|path| path.is_file())
            .and_then(|path| path.parent().map(Path::to_path_buf))
    })
}

pub(super) fn clang_tidy(context: &Context<'_>, tool: &Tool, directory: &Path) -> Vec<Diagnostic> {
    let Some(database) = fs::read(directory.join("compile_commands.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<Value>>(&bytes).ok())
    else {
        return Vec::new();
    };
    let listed: HashSet<_> = database
        .iter()
        .filter_map(|entry| {
            let file = entry["file"].as_str()?;
            let parent = Path::new(entry["directory"].as_str().unwrap_or(""));
            if Path::new(file).is_absolute() {
                path_relative(context.root, file)
            } else {
                path_relative(context.root, &parent.join(file).to_string_lossy())
            }
        })
        .collect();
    let files: Vec<_> = targets(context, &[Language::Cpp])
        .into_iter()
        .filter(|path| {
            listed.contains(path.trim_start_matches("./"))
                && path
                    .rsplit('.')
                    .next()
                    .is_some_and(|ext| matches!(ext, "c" | "cc" | "cpp" | "cxx"))
        })
        .collect();
    let mut diagnostics = Vec::new();
    let directory = directory.to_string_lossy();
    for batch in batches(&files) {
        let arguments = ["-p", &directory, "--quiet"]
            .into_iter()
            .chain(batch.iter().map(String::as_str));
        let Ok(result) = tool.run(context.root, arguments, Duration::from_secs(300)) else {
            continue;
        };
        for line in result.stdout.lines() {
            let Some(capture) = CLANG_TIDY.captures(line) else {
                continue;
            };
            let Some(path) = path_relative(context.root, &capture[1]) else {
                continue;
            };
            let Some(check) = capture[6]
                .split(',')
                .find(|entry| !entry.is_empty() && *entry != "-warnings-as-errors")
            else {
                continue;
            };
            diagnostics.push(lint(
                format!("clang-tidy/{check}"),
                severity(&capture[4]),
                path,
                capture[2].parse().unwrap_or_default(),
                capture[3].parse().unwrap_or_default(),
                &capture[5],
                "",
                "C++ Lint",
                false,
            ));
        }
    }
    diagnostics
}

fn cpp_dotnet_targets(context: &Context<'_>) -> Vec<String> {
    let solutions: Vec<_> = context
        .project_candidates
        .iter()
        .filter(|path| path.ends_with(".sln") || path.ends_with(".slnx"))
        .map(|path| command_target(path))
        .collect();
    let projects: Vec<_> = context
        .project_candidates
        .iter()
        .filter(|path| path.ends_with(".vcxproj"))
        .map(|path| command_target(path))
        .collect();
    if solutions.is_empty() || projects.is_empty() {
        projects
    } else {
        solutions
    }
}

fn csharp_targets(
    context: &Context<'_>,
    solution_extensions: &[&str],
) -> (Vec<String>, Vec<Diagnostic>) {
    const MAX_PROJECTS: usize = 32;
    let (ignore, excludes) = ignore_matchers(context.root, &context.config.exclude);
    let allowed = |path: &str| !ignore.is_match(path) && !excludes.is_match(path);
    let projects = context
        .project_candidates
        .iter()
        .filter(|path| path.ends_with(".csproj"));
    if projects.clone().all(|path| allowed(path))
        && let Some(solution) = solution_extensions.iter().find_map(|extension| {
            context
                .project_candidates
                .iter()
                .find(|path| !path.contains('/') && path.ends_with(extension) && allowed(path))
        })
    {
        return (vec![command_target(solution)], Vec::new());
    }

    let mut cold = Vec::new();
    let mut restored = Vec::new();
    for path in projects.filter(|path| allowed(path)) {
        let project = Path::new(path);
        let default_assets = context
            .root
            .join(project)
            .with_file_name("obj")
            .join("project.assets.json");
        let central_assets = context
            .root
            .join("artifacts/obj")
            .join(project.file_stem().unwrap_or_default())
            .join("project.assets.json");
        if default_assets.is_file() || central_assets.is_file() {
            restored.push(path);
        } else {
            cold.push(path);
        }
    }

    let over_cap = restored.len().saturating_sub(MAX_PROJECTS);
    let mut reasons = Vec::new();
    if !cold.is_empty() {
        reasons.push(format!(
            "{} with no restore evidence (project.assets.json)",
            cold.len()
        ));
    }
    if over_cap != 0 {
        reasons.push(format!("{over_cap} beyond the {MAX_PROJECTS}-project cap"));
    }
    let notices = cold.first().or_else(|| restored.get(MAX_PROJECTS)).map(|path| {
        let count = cold.len() + over_cap;
        let plural = if count == 1 { "" } else { "s" };
        lint(
            "dotnet/projects-skipped", Severity::Info, path.as_str(), 0, 0,
            format!("Build-backed C# lint skipped {count} project{plural}: {}", reasons.join("; ")),
            "Run `dotnet restore` (or a build) for the projects you want analyzed, or add a root .sln so one solution pass covers them.",
            "C# Lint", false,
        )
    }).into_iter().collect();
    (
        restored
            .into_iter()
            .take(MAX_PROJECTS)
            .map(|path| command_target(path))
            .collect(),
        notices,
    )
}

fn lookup_tag<'a>(regex: &Regex, content: &'a str) -> Option<&'a str> {
    regex.captures(content)?.get(1).map(|item| item.as_str())
}

pub(super) fn roslynator(context: &Context<'_>, tool: &Tool) -> Vec<Diagnostic> {
    let (targets, notices) = csharp_targets(context, &[".sln"]);
    let mut diagnostics = Vec::new();
    let assemblies = dotnet_analyzers();
    for target in targets {
        let Ok(folder) = tempfile::tempdir() else {
            continue;
        };
        let output = folder.path().join("report.xml");
        let mut args = vec![
            "analyze".into(),
            target.into(),
            "--output".into(),
            output.clone().into_os_string(),
        ];
        if !assemblies.is_empty() {
            args.push("--analyzer-assemblies".into());
            args.extend(assemblies.iter().map(|path| path.as_os_str().to_owned()));
        }
        if tool.run(context.root, args, ANALYSIS).is_err() {
            continue;
        }
        let Ok(report) = fs::read_to_string(output) else {
            continue;
        };
        diagnostics.extend(roslyn_diagnostics(context.root, &report));
    }
    diagnostics.extend(notices);
    diagnostics
}

fn roslyn_diagnostics(root: &Path, report: &str) -> Vec<Diagnostic> {
    ROSLYN_DIAGNOSTIC
        .captures_iter(report)
        .filter_map(|captured| {
            let id = &captured[1];
            if !matches!(
                id,
                "AsyncFixer01"
                    | "AsyncFixer02"
                    | "AsyncFixer03"
                    | "MA0040"
                    | "MA0042"
                    | "MA0045"
                    | "CS0219"
                    | "CS0162"
                    | "IDISP001"
            ) {
                return None;
            }
            let body = &captured[0];
            let path = lookup_tag(&ROSLYN_FILE, body)
                .filter(|path| !path.trim().is_empty())
                .and_then(|item| path_relative(root, &decode(item.trim())))?;
            let message = decode(lookup_tag(&ROSLYN_MESSAGE, body).unwrap_or_default().trim());
            let location = ROSLYN_LOCATION
                .find(body)
                .map_or_else(BTreeMap::new, |tag| attrs(tag.as_str()));
            Some(lint(
                format!("dotnet/{id}"),
                Severity::Warning,
                path,
                location
                    .get("Line")
                    .and_then(|line| line.parse().ok())
                    .unwrap_or(1),
                location
                    .get("Character")
                    .and_then(|column| column.parse().ok())
                    .unwrap_or(1),
                message,
                "",
                "C# Lint",
                false,
            ))
        })
        .collect()
}

fn jb_rank(level: &str) -> u8 {
    match level {
        "HINT" => 0,
        "SUGGESTION" => 1,
        "ERROR" => 3,
        _ => 2,
    }
}

pub(super) fn jb(context: &Context<'_>, tool: &Tool, language: Language) -> Vec<Diagnostic> {
    let cpp = language == Language::Cpp;
    let config = if cpp {
        &context.config.lint.cpp
    } else {
        &context.config.lint.csharp
    };
    let floor = field(config, "jbSeverityFloor", "WARNING");
    let excludes: HashSet<_> = config["jbExcludeTypes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let (targets, notices) = if cpp {
        (cpp_dotnet_targets(context), Vec::new())
    } else {
        csharp_targets(context, &[".sln", ".slnx"])
    };
    let mut diagnostics = Vec::new();
    for target in targets {
        let Ok(caches) = tempfile::tempdir() else {
            continue;
        };
        let report = caches.path().join("report.xml");
        let settings = caches.path().join("slopdetector.DotSettings");
        if fs::write(
            &settings,
            include_bytes!("../../../data/slopdetector.DotSettings"),
        )
        .is_err()
        {
            continue;
        }
        let settings_arg = format!("--settings={}", settings.display());
        let output_arg = format!("--output={}", report.display());
        let home_arg = format!("--caches-home={}", caches.path().display());
        let level_arg = format!("--severity={floor}");
        let mut args = vec![
            "inspectcode",
            &target,
            "--format=Xml",
            &output_arg,
            &home_arg,
            &level_arg,
            &settings_arg,
        ];
        let project_arg = format!("--project={}", field(config, "jbProjects", ""));
        if !project_arg.ends_with('=') {
            args.push(&project_arg);
        }
        if cpp {
            args.push("--no-build");
        }
        if tool
            .run(context.root, args, Duration::from_secs(600))
            .is_err()
        {
            continue;
        }
        let Ok(text) = fs::read_to_string(report) else {
            continue;
        };
        if !text.contains("<Project ") {
            continue;
        }
        let types: BTreeMap<_, _> = JB_TYPE
            .find_iter(&text)
            .filter_map(|item| {
                let entry = attrs(item.as_str());
                Some((
                    *entry.get("Id")?,
                    jb_rank(entry.get("Severity").unwrap_or(&"WARNING")),
                ))
            })
            .collect();
        for issue in JB_ISSUE.find_iter(&text) {
            let issue = attrs(issue.as_str());
            let Some(kind) = issue.get("TypeId") else {
                continue;
            };
            let level = types.get(kind).copied().unwrap_or(2);
            if kind.starts_with("Cpp") != cpp || excludes.contains(kind) || level < jb_rank(floor) {
                continue;
            }
            let Some(path) = issue
                .get("File")
                .and_then(|path| path_relative(context.root, &decode(path)))
            else {
                continue;
            };
            diagnostics.push(lint(
                format!("jb/{kind}"),
                if level >= 2 {
                    Severity::Warning
                } else {
                    Severity::Info
                },
                path,
                issue
                    .get("Line")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(1),
                1,
                decode(issue.get("Message").unwrap_or(&"")),
                "",
                if cpp { "C++ Lint" } else { "C# Lint" },
                false,
            ));
        }
    }
    diagnostics.extend(notices);
    diagnostics
}

pub(super) fn dedupe(diagnostics: &mut Vec<Diagnostic>) {
    let mut seen = HashSet::new();
    diagnostics.retain(|diagnostic| {
        if !matches!(diagnostic.category.as_str(), "C++ Lint" | "C# Lint") {
            return true;
        }
        let raw = diagnostic
            .rule
            .split_once('/')
            .map_or(diagnostic.rule.as_str(), |(_, raw)| raw);
        let canonical = match raw.strip_prefix("CppClangTidy") {
            Some(kind) => KEBAB.replace_all(kind, "$1-$2").to_ascii_lowercase(),
            None => raw.to_owned(),
        };
        seen.insert((diagnostic.file_path.clone(), diagnostic.line, canonical))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roslyn_report_keeps_only_upstream_rules_with_source_locations() {
        let report = r#"
          <Diagnostic Id="AsyncFixer01"><Message>Check &quot;await&quot;</Message><FilePath>src/Main.cs</FilePath><Location Line="3" Character="9" /></Diagnostic>
          <Diagnostic Id="CS0219"><Message>Unused</Message><FilePath>src/Main.cs</FilePath></Diagnostic>
          <Diagnostic Id="IDISP001"><Message>Dispose</Message><FilePath>src/Main.cs</FilePath></Diagnostic>
          <Diagnostic Id="MA9999"><FilePath>src/Main.cs</FilePath></Diagnostic>
          <Diagnostic Id="RCS1001"><FilePath>src/Main.cs</FilePath></Diagnostic>
          <Diagnostic Id="MA0040"><Message>Summary</Message></Diagnostic>
        "#;
        let diagnostics = roslyn_diagnostics(Path::new("."), report);
        assert_eq!(
            diagnostics
                .iter()
                .map(|finding| finding.rule.as_str())
                .collect::<Vec<_>>(),
            ["dotnet/AsyncFixer01", "dotnet/CS0219", "dotnet/IDISP001"]
        );
        assert_eq!(diagnostics[0].message, "Check \"await\"");
        assert_eq!((diagnostics[0].line, diagnostics[0].column), (3, 9));
        assert_eq!((diagnostics[1].line, diagnostics[1].column), (1, 1));
    }

    #[test]
    fn cppcheck_arguments_keep_inline_suppressions_and_whole_program_analysis() {
        let files = ["code.cpp".to_owned()];
        let defaults = cppcheck_args(&files, "warning,performance,portability");
        assert!(defaults.iter().any(|arg| arg == "--inline-suppr"));
        assert!(defaults.iter().any(|arg| arg == "--language=c++"));
        assert!(defaults.iter().any(|arg| arg.starts_with("-j")));
        let whole_program = cppcheck_args(&files, "warning, unusedFunction");
        assert!(!whole_program.iter().any(|arg| arg.starts_with("-j")));
    }
}
