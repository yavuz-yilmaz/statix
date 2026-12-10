use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::Value;

use crate::engines::Context;
use crate::engines::tools::{
    Tool, batches, enabled, field, finish, missing, numeric, path_relative, ruff, targets,
};
use crate::model::{Diagnostic, EngineName, EngineResult, Language, Severity};

const ENGINE: EngineName = EngineName::Format;
const TIMEOUT: Duration = Duration::from_secs(60);
const LONG_TIMEOUT: Duration = Duration::from_secs(120);
const JS: &[Language] = &[Language::TypeScript, Language::JavaScript];
static RUST_DIFF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^Diff in (.+) at line (\d+)").unwrap());
static CLANG_ERROR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(.+?):\d+:\d+: error: code should be clang-formatted \[-Wclang-format-violations\]$",
    )
    .unwrap()
});
static JAVA_STYLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"googleJavaFormat|google-java-format|fmt-maven-plugin").unwrap());
static JAVA_AOSP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\.aosp\(\)|<style>\s*AOSP\s*</style>|--aosp").unwrap());
static ANSI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1B\[[0-?]*[ -/]*[@-~]").unwrap());

fn issue(
    path: String,
    rule: &str,
    line: usize,
    column: usize,
    message: impl Into<String>,
    tool: &str,
) -> Diagnostic {
    let help = match tool {
        "" => "Run `slopdetector fix` to auto-format".into(),
        "google-java-format" | "scalafmt" => {
            format!("Run `slopdetector fix` to format it with {tool}")
        }
        _ => format!("Run `slopdetector fix` to auto-format with {tool}"),
    };
    let mut diagnostic = Diagnostic::new(
        ENGINE,
        rule,
        Severity::Warning,
        path,
        line,
        column,
        message,
        help,
    );
    diagnostic.category = "Format".into();
    diagnostic.fixable = true;
    diagnostic
}

fn biome(context: &Context<'_>, tool: &Tool, paths: &[String]) -> Vec<Diagnostic> {
    let decorators = fs::read_to_string(context.root.join("tsconfig.json")).is_ok_and(|config| {
        config.lines().any(|line| {
            line.to_ascii_lowercase().contains("experimentaldecorators") && line.contains("true")
        })
    });
    let mut reports = Vec::new();
    for batch in batches(paths) {
        let arguments = ["format", "--reporter=json"]
            .into_iter()
            .chain(batch.iter().map(String::as_str));
        let Ok(result) = tool.run(context.root, arguments, TIMEOUT) else {
            continue;
        };
        for report in [&result.stdout, &result.stderr] {
            for entry in report
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            {
                let Some(diagnostics) = entry["diagnostics"].as_array() else {
                    continue;
                };
                for diagnostic in diagnostics {
                    let location = &diagnostic["location"];
                    let Some(path) = location["path"]
                        .as_str()
                        .and_then(|path| path_relative(context.root, path))
                    else {
                        continue;
                    };
                    let raw = field(diagnostic, "message", "");
                    let lower = raw.to_ascii_lowercase();
                    let message = if raw.is_empty() || lower.contains("would have printed") {
                        "File is not formatted correctly"
                    } else {
                        raw
                    };
                    if decorators
                        && (lower.contains("decorator") || lower.contains("parsing error"))
                    {
                        continue;
                    }
                    reports.push(issue(
                        path,
                        "formatting",
                        numeric(&location["start"], "line"),
                        numeric(&location["start"], "column"),
                        message,
                        "",
                    ));
                }
            }
        }
    }
    reports
}

fn line_reports(
    context: &Context<'_>,
    tool: &Tool,
    paths: &[String],
    arguments: &[&str],
    rule: &str,
    message: &str,
    kind: ListedFiles,
) -> Vec<Diagnostic> {
    let known: HashSet<_> = paths
        .iter()
        .filter_map(|path| path_relative(context.root, path))
        .collect();
    let mut findings = Vec::new();
    let mut seen = BTreeSet::new();
    for batch in batches(paths) {
        let args = arguments
            .iter()
            .copied()
            .chain(batch.iter().map(String::as_str));
        let response = tool.run(context.root, args, LONG_TIMEOUT);
        let mut added = 0;
        if let Ok(ref report) = response {
            let displayed = match kind {
                ListedFiles::Clang => &report.stderr,
                _ => report.output(),
            };
            for raw in displayed.lines() {
                let raw = raw.trim_end_matches('\r');
                let path = match kind {
                    ListedFiles::Diff => {
                        let Some(path) = raw.strip_prefix("--- ") else {
                            continue;
                        };
                        let stripped = ANSI.replace_all(path, "");
                        path_relative(
                            context.root,
                            stripped.strip_prefix("a/").unwrap_or(&stripped),
                        )
                    }
                    ListedFiles::Clang => CLANG_ERROR
                        .captures(raw)
                        .and_then(|capture| path_relative(context.root, &capture[1])),
                    ListedFiles::Plain(_) => path_relative(
                        context.root,
                        raw.trim().strip_prefix("file://").unwrap_or(raw.trim()),
                    ),
                };
                if let Some(path) = path.filter(|path| known.contains(path)) {
                    added += 1;
                    if seen.insert(path.clone()) {
                        let formatter = match kind {
                            ListedFiles::Diff => "ruff",
                            ListedFiles::Clang => "clang-format",
                            ListedFiles::Plain(tool) => tool,
                        };
                        findings.push(issue(path, rule, 0, 0, message, formatter));
                    }
                }
            }
        }
        let failed = response.as_ref().map_or(true, |output| match rule {
            "scala-formatting" => output
                .status
                .code()
                .is_none_or(|status| status != 0 && (status != 1 || added == 0)),
            "java-formatting" => !output.status.success(),
            _ => false,
        });
        if failed && matches!(rule, "scala-formatting" | "java-formatting") {
            let error = match response {
                Ok(output) if !output.stderr.trim().is_empty() => output.stderr,
                Ok(output) if !output.stdout.trim().is_empty() => output.stdout,
                Ok(output) => format!("Exit code {}", output.status),
                Err(error) => error.to_string(),
            };
            let (tool, help) = if rule == "scala-formatting" {
                (
                    "scalafmt",
                    "Check the scalafmt installation and .scalafmt.conf, then rerun the scan",
                )
            } else {
                (
                    "google-java-format",
                    "Check the tool and project configuration. Bundled tools: slopdetector tools --java (requires JDK 21+)",
                )
            };
            let mut diagnostic = Diagnostic::new(
                ENGINE,
                rule,
                Severity::Error,
                &batch[0],
                0,
                0,
                format!("{tool} failed: {}", error.trim()),
                help,
            );
            diagnostic.category = "Format".into();
            findings.push(diagnostic);
        }
    }
    findings
}

#[derive(Clone, Copy)]
enum ListedFiles {
    Diff,
    Clang,
    Plain(&'static str),
}

fn cargo(context: &Context<'_>, tool: &Tool, paths: &[String]) -> Vec<Diagnostic> {
    let known: HashSet<_> = paths.iter().collect();
    let Ok(result) = tool.run(context.root, ["fmt", "--check"], TIMEOUT) else {
        return Vec::new();
    };
    result
        .output()
        .lines()
        .filter_map(|line| {
            let capture = RUST_DIFF.captures(line)?;
            let path = path_relative(context.root, &capture[1])?;
            known.contains(&path).then(|| {
                issue(
                    path,
                    "rust-formatting",
                    capture[2].parse().unwrap_or_default(),
                    0,
                    "Rust file is not formatted correctly",
                    "rustfmt",
                )
            })
        })
        .collect()
}

fn ruby(context: &Context<'_>, tool: &Tool, paths: &[String]) -> Vec<Diagnostic> {
    let known: HashSet<_> = paths.iter().collect();
    let mut findings = Vec::new();
    let Ok(result) = tool.run(
        context.root,
        ["--format", "json", "--only", "Layout"],
        TIMEOUT,
    ) else {
        return findings;
    };
    let Some(parsed) = result.json() else {
        return findings;
    };
    if let Some(files) = parsed["files"].as_array() {
        for file in files {
            let Some(path) = file["path"]
                .as_str()
                .and_then(|path| path_relative(context.root, path))
            else {
                continue;
            };
            if !known.contains(&path) {
                continue;
            }
            let Some(offenses) = file["offenses"].as_array() else {
                continue;
            };
            for offense in offenses {
                let mut diagnostic = issue(
                    path.clone(),
                    field(offense, "cop_name", "ruby-formatting"),
                    numeric(&offense["location"], "start_line"),
                    numeric(&offense["location"], "start_column"),
                    field(offense, "message", "Ruby formatting issue"),
                    "",
                );
                diagnostic.fixable = offense["correctable"].as_bool().unwrap_or_default();
                findings.push(diagnostic);
            }
        }
    }
    findings
}

fn php(context: &Context<'_>, tool: &Tool, paths: &[String]) -> Vec<Diagnostic> {
    let known: HashSet<_> = paths.iter().collect();
    let Ok(result) = tool.run(
        context.root,
        ["fix", "--dry-run", "--format=json", "."],
        TIMEOUT,
    ) else {
        return Vec::new();
    };
    result
        .json()
        .and_then(|parsed| parsed["files"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|entry| {
            entry["name"]
                .as_str()
                .and_then(|path| path_relative(context.root, path))
        })
        .filter(|path| known.contains(path))
        .map(|path| {
            issue(
                path,
                "php-formatting",
                0,
                0,
                "PHP file is not formatted correctly",
                "",
            )
        })
        .collect()
}

fn dotnet(context: &Context<'_>, tool: &Tool, paths: &[String]) -> Vec<Diagnostic> {
    let known: HashSet<_> = paths.iter().collect();
    let members = context
        .project_candidates
        .iter()
        .filter(|entry| entry.ends_with(".csproj"))
        .any(|project| {
            Path::new(project).parent().is_some_and(|parent| {
                context
                    .root
                    .join(parent)
                    .join("obj/project.assets.json")
                    .is_file()
            })
        });
    if !members {
        return Vec::new();
    }
    let solutions: Vec<_> = context
        .project_candidates
        .iter()
        .filter(|entry| entry.ends_with(".sln") || entry.ends_with(".slnx"))
        .collect();
    let projects: Vec<_> = if solutions.is_empty() {
        context
            .project_candidates
            .iter()
            .filter(|entry| entry.ends_with(".csproj"))
            .collect()
    } else {
        solutions
    };
    let mut seen = BTreeSet::new();
    for project in projects {
        let Ok(directory) = tempfile::tempdir() else {
            continue;
        };
        let report = directory.path().join("report.json");
        let project_target = crate::engines::tools::command_target(project);
        let output = tool.run(
            context.root,
            [
                "format",
                "whitespace",
                &project_target,
                "--no-restore",
                "--verify-no-changes",
                "--report",
                &report.to_string_lossy(),
            ],
            Duration::from_secs(180),
        );
        if output.is_err() {
            continue;
        }
        let Some(parsed) = fs::read(report)
            .ok()
            .and_then(|data| serde_json::from_slice::<Vec<Value>>(&data).ok())
        else {
            continue;
        };
        for entry in parsed {
            if !entry["FileChanges"]
                .as_array()
                .is_some_and(|changes| !changes.is_empty())
            {
                continue;
            }
            if let Some(path) = entry["FilePath"]
                .as_str()
                .or_else(|| entry["FileName"].as_str())
                .and_then(|path| path_relative(context.root, path))
                .filter(|path| known.contains(path))
            {
                seen.insert(path);
            }
        }
    }
    seen.into_iter()
        .map(|path| {
            issue(
                path,
                "csharp-formatting",
                0,
                0,
                "C# file is not formatted correctly",
                "dotnet format",
            )
        })
        .collect()
}

pub(crate) fn java_style(root: &Path) -> Option<bool> {
    for name in ["pom.xml", "build.gradle", "build.gradle.kts"] {
        let path = root.join(name);
        if !path
            .metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= 1_048_576)
        {
            continue;
        }
        if let Ok(data) = fs::read_to_string(path)
            && JAVA_STYLE.is_match(&data)
        {
            return Some(JAVA_AOSP.is_match(&data));
        }
    }
    None
}

fn apply(
    result: &mut EngineResult,
    ran: &mut bool,
    name: &str,
    tool: Option<Tool>,
    work: impl FnOnce(&Tool) -> Vec<Diagnostic>,
) {
    if let Some(tool) = tool {
        *ran = true;
        result.diagnostics.extend(work(&tool));
    } else {
        missing(result, name);
    }
}

pub fn run(context: &Context<'_>) -> EngineResult {
    let mut result = EngineResult::new(ENGINE, Vec::new());
    let mut ran = false;
    let paths = targets(context, JS);
    if !paths.is_empty() {
        if ["biome.json", "biome.jsonc"]
            .iter()
            .any(|name| context.root.join(name).is_file())
        {
            apply(
                &mut result,
                &mut ran,
                "biome",
                Tool::available("biome"),
                |tool| biome(context, tool, &paths),
            );
        } else {
            ran = true;
        }
    }
    let paths = targets(context, &[Language::Python]);
    if !paths.is_empty() {
        apply(&mut result, &mut ran, "ruff", ruff(context), |tool| {
            line_reports(
                context,
                tool,
                &paths,
                &["format", "--check", "--diff", "--force-exclude"],
                "python-formatting",
                "Python file is not formatted correctly",
                ListedFiles::Diff,
            )
        });
    }
    let paths = targets(context, &[Language::Go]);
    if !paths.is_empty() {
        apply(
            &mut result,
            &mut ran,
            "gofmt",
            Tool::available("gofmt"),
            |tool| {
                line_reports(
                    context,
                    tool,
                    &paths,
                    &["-l"],
                    "go-formatting",
                    "Go file is not formatted correctly",
                    ListedFiles::Plain("gofmt"),
                )
            },
        );
    }
    let paths = targets(context, &[Language::Rust]);
    if !paths.is_empty() {
        if Tool::available("rustfmt").is_none() {
            missing(&mut result, "rustfmt");
        } else {
            apply(
                &mut result,
                &mut ran,
                "cargo",
                Tool::available("cargo"),
                |tool| cargo(context, tool, &paths),
            );
        }
    }
    let paths = targets(context, &[Language::Ruby]);
    if !paths.is_empty() {
        apply(
            &mut result,
            &mut ran,
            "rubocop",
            Tool::available("rubocop"),
            |tool| ruby(context, tool, &paths),
        );
    }
    let paths = targets(context, &[Language::Php]);
    if !paths.is_empty() {
        apply(
            &mut result,
            &mut ran,
            "php-cs-fixer",
            Tool::available("php-cs-fixer"),
            |tool| php(context, tool, &paths),
        );
    }
    let paths = targets(context, &[Language::Java]);
    if !paths.is_empty()
        && let Some(aosp) = java_style(context.root)
    {
        let flags: &[&str] = if aosp {
            &["--aosp", "--dry-run"]
        } else {
            &["--dry-run"]
        };
        apply(
            &mut result,
            &mut ran,
            "google-java-format",
            Tool::available("google-java-format"),
            |tool| {
                line_reports(
                    context,
                    tool,
                    &paths,
                    flags,
                    "java-formatting",
                    "Java file is not formatted with google-java-format",
                    ListedFiles::Plain("google-java-format"),
                )
            },
        );
    }
    let paths = targets(context, &[Language::Scala]);
    if !paths.is_empty() && context.root.join(".scalafmt.conf").is_file() {
        apply(
            &mut result,
            &mut ran,
            "scalafmt",
            Tool::available("scalafmt"),
            |tool| {
                line_reports(
                    context,
                    tool,
                    &paths,
                    &["--non-interactive", "--list"],
                    "scala-formatting",
                    "Scala file is not formatted with scalafmt",
                    ListedFiles::Plain("scalafmt"),
                )
            },
        );
    }
    let paths = targets(context, &[Language::CSharp]);
    if !paths.is_empty() && enabled(&context.config.lint.csharp, "projectEvaluation", false) {
        apply(
            &mut result,
            &mut ran,
            "dotnet",
            Tool::available("dotnet"),
            |tool| dotnet(context, tool, &paths),
        );
    }
    let paths = targets(context, &[Language::Cpp]);
    if !paths.is_empty()
        && [".clang-format", "_clang-format"]
            .iter()
            .any(|name| context.root.join(name).is_file())
    {
        apply(
            &mut result,
            &mut ran,
            "clang-format",
            Tool::available("clang-format"),
            |tool| {
                line_reports(
                    context,
                    tool,
                    &paths,
                    &["--dry-run", "--Werror", "--"],
                    "cpp-formatting",
                    "C/C++ file is not formatted correctly",
                    ListedFiles::Clang,
                )
            },
        );
    }
    result.failed = result.diagnostics.iter().any(|diagnostic| {
        diagnostic.rule == "scala-formatting" && diagnostic.severity == Severity::Error
    });
    finish(result, ran, "no formatter for the detected languages")
}
