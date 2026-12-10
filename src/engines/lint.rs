#[path = "lint/javascript.rs"]
mod javascript;
#[path = "lint/javascript_context.rs"]
mod javascript_context;
#[path = "lint/system.rs"]
mod system;

pub(crate) fn expo_findings(output: &str) -> Vec<crate::model::Diagnostic> {
    javascript::expo_findings(output)
}

use std::io;
use std::time::Duration;

use crate::engines::Context;
use crate::engines::tools::{
    Tool, batches, enabled, field, finish, missing, numeric, path_relative, ruff, targets,
};
use crate::model::{Diagnostic, EngineName, EngineResult, Language, Severity};

const ENGINE: EngineName = EngineName::Lint;

#[allow(clippy::too_many_arguments)]
fn lint(
    rule: impl Into<String>,
    severity: Severity,
    file: impl Into<String>,
    line: usize,
    column: usize,
    message: impl Into<String>,
    help: impl Into<String>,
    category: &str,
    fixable: bool,
) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(ENGINE, rule, severity, file, line, column, message, help);
    diagnostic.category = category.into();
    diagnostic.fixable = fixable;
    diagnostic
}

fn severity(value: &str) -> Severity {
    if value.eq_ignore_ascii_case("error") {
        Severity::Error
    } else {
        Severity::Warning
    }
}

fn ruff_notice(rule: &str, message: impl Into<String>, severity: Severity) -> Diagnostic {
    lint(rule, severity, ".", 0, 0, message, "", "Python Lint", false)
}

fn is_exported_by_consumer(context: &Context<'_>, file: &str, name: &str) -> bool {
    let Some(package_dir) = file.strip_suffix("/__init__.py") else {
        return false;
    };
    let path = std::path::Path::new(package_dir);
    let Some(package) = path.file_name().and_then(|part| part.to_str()) else {
        return false;
    };
    let parent = path.parent();
    let prefix = format!("from {package} import ");
    context
        .project_files
        .iter()
        .filter(|file| {
            file.language == Language::Python && std::path::Path::new(&file.path).parent() == parent
        })
        .any(|file| {
            file.text.lines().enumerate().any(|(index, line)| {
                let Some(imports) = line.trim_start().strip_prefix(&prefix) else {
                    return false;
                };
                let mut list = imports.to_owned();
                if imports.starts_with('(') && !imports.contains(')') {
                    for line in file.text.lines().skip(index + 1).take(100) {
                        list.push(' ');
                        list.push_str(line.split('#').next().unwrap_or(""));
                        if line.contains(')') {
                            break;
                        }
                    }
                }
                list.replace(['(', ')'], "")
                    .split(',')
                    .any(|entry| entry.split_whitespace().next() == Some(name))
            })
        })
}

fn python(context: &Context<'_>, tool: &Tool, paths: &[String]) -> Vec<Diagnostic> {
    let mut findings = Vec::new();
    for batch in batches(paths) {
        let args = ["check", "--output-format=json", "--force-exclude"]
            .into_iter()
            .chain(batch.iter().map(String::as_str));
        let report = tool.run(context.root, args, Duration::from_secs(60));
        let output = match report {
            Ok(output) if matches!(output.status.code(), Some(0 | 1)) => output,
            Ok(output) => {
                let message = if output.stderr.is_empty() {
                    "Python lint did not complete."
                } else {
                    output.stderr.trim_end()
                };
                findings.push(ruff_notice("ruff/engine-error", message, Severity::Error));
                continue;
            }
            Err(error) => {
                findings.push(ruff_notice(
                    "ruff/engine-error",
                    error.to_string(),
                    Severity::Error,
                ));
                continue;
            }
        };
        for warning in output.stderr.lines() {
            if let Some(start) = warning.find("Unsupported by the aislop Python engine:") {
                findings.push(ruff_notice(
                    "ruff/unsupported-rules",
                    &warning[start..],
                    Severity::Info,
                ));
            }
        }
        let Some(entries) = output.json().and_then(|output| output.as_array().cloned()) else {
            findings.push(ruff_notice(
                "ruff/engine-error",
                "Python lint output could not be read.",
                Severity::Error,
            ));
            continue;
        };
        for entry in entries {
            let Some(file) = entry["filename"]
                .as_str()
                .and_then(|name| path_relative(context.root, name))
            else {
                continue;
            };
            let code = field(&entry, "code", "syntax-error");
            let message = field(&entry, "message", "");
            let name = message
                .strip_prefix('`')
                .and_then(|message| message.split('`').next());
            if code == "F401"
                && name.is_some_and(|name| is_exported_by_consumer(context, &file, name))
            {
                continue;
            }
            let level = if code.starts_with(['E', 'F']) {
                Severity::Error
            } else {
                Severity::Warning
            };
            findings.push(lint(
                format!("ruff/{code}"),
                level,
                file,
                numeric(&entry["location"], "row"),
                numeric(&entry["location"], "column"),
                message,
                "",
                "Python Lint",
                entry["fix"]["applicability"].as_str() == Some("safe"),
            ));
        }
    }
    findings
}

fn apply(
    result: &mut EngineResult,
    ran: &mut bool,
    name: &str,
    tool: Option<Tool>,
    work: impl FnOnce(&Tool) -> io::Result<Vec<Diagnostic>>,
) {
    if let Some(tool) = tool {
        *ran = true;
        match work(&tool) {
            Ok(findings) => result.diagnostics.extend(findings),
            Err(error) => {
                result.failed = true;
                result.skipped = true;
                let reason = format!("{name}: {error}");
                if let Some(existing) = &mut result.skip_reason {
                    existing.push_str("; ");
                    existing.push_str(&reason);
                } else {
                    result.skip_reason = Some(reason);
                }
            }
        }
    } else {
        missing(result, name);
    }
}

pub fn run(context: &Context<'_>) -> EngineResult {
    let mut result = EngineResult::new(ENGINE, Vec::new());
    let mut ran = false;
    let has = |language| context.files.iter().any(|file| file.language == language);
    if has(Language::TypeScript) || has(Language::JavaScript) {
        apply(
            &mut result,
            &mut ran,
            "oxlint",
            Tool::available("oxlint"),
            |tool| javascript::oxlint(context, tool),
        );
        if context.config.lint.typecheck {
            apply(
                &mut result,
                &mut ran,
                "tsc",
                Tool::available("tsc"),
                |tool| Ok(javascript::typecheck(context, tool)),
            );
        }
        if context.config.lint.expo_doctor {
            apply(
                &mut result,
                &mut ran,
                "expo-doctor",
                Tool::available("expo-doctor"),
                |tool| Ok(javascript::expo(context, tool)),
            );
        }
    }
    if has(Language::Python) {
        let paths = targets(context, &[Language::Python]);
        apply(&mut result, &mut ran, "ruff", ruff(context), |tool| {
            Ok(python(context, tool, &paths))
        });
    }
    if has(Language::Go) {
        apply(
            &mut result,
            &mut ran,
            "golangci-lint",
            Tool::available("golangci-lint"),
            |tool| system::go(context, tool),
        );
    }
    if has(Language::Rust) {
        let tool = Tool::available("cargo");
        if Tool::available("clippy-driver").is_none() {
            missing(&mut result, "clippy");
        }
        apply(&mut result, &mut ran, "cargo", tool, |tool| {
            Ok(system::clippy(context, tool))
        });
    }
    if has(Language::Ruby) {
        apply(
            &mut result,
            &mut ran,
            "rubocop",
            Tool::available("rubocop"),
            |tool| Ok(system::rubocop(context, tool)),
        );
    }
    if has(Language::Java) {
        apply(
            &mut result,
            &mut ran,
            "pmd",
            Tool::available("pmd"),
            |tool| Ok(system::pmd(context, tool)),
        );
        if let Some(config) = system::checkstyle_config(context.root) {
            apply(
                &mut result,
                &mut ran,
                "checkstyle",
                Tool::available("checkstyle"),
                |tool| Ok(system::checkstyle(context, tool, config)),
            );
        }
    }
    let cpp = &context.config.lint.cpp;
    if has(Language::Cpp) {
        if enabled(cpp, "cppcheck", true) {
            apply(
                &mut result,
                &mut ran,
                "cppcheck",
                Tool::available("cppcheck"),
                |tool| Ok(system::cppcheck(context, tool)),
            );
        }
        if enabled(cpp, "clangTidy", true)
            && let Some(target) = system::compile_commands_dir(context)
        {
            apply(
                &mut result,
                &mut ran,
                "clang-tidy",
                Tool::available("clang-tidy"),
                |tool| Ok(system::clang_tidy(context, tool, &target)),
            );
        }
        if enabled(cpp, "jb", false) {
            apply(&mut result, &mut ran, "jb", Tool::available("jb"), |tool| {
                Ok(system::jb(context, tool, Language::Cpp))
            });
        }
    }
    let csharp = &context.config.lint.csharp;
    if has(Language::CSharp) && enabled(csharp, "projectEvaluation", false) {
        if enabled(csharp, "roslynator", true) {
            apply(
                &mut result,
                &mut ran,
                "roslynator",
                Tool::available("roslynator"),
                |tool| Ok(system::roslynator(context, tool)),
            );
        }
        if enabled(csharp, "jb", true) {
            apply(&mut result, &mut ran, "jb", Tool::available("jb"), |tool| {
                Ok(system::jb(context, tool, Language::CSharp))
            });
        }
    }
    system::dedupe(&mut result.diagnostics);
    finish(result, ran, "no linter for the detected languages")
}
