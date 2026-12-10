use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use super::{audit, finding};
use crate::engines::Context;
use crate::engines::tools::{Tool, enabled, numeric, path_relative};
use crate::model::{Diagnostic, Severity};

const FAILED: &str = "security/jvm-analysis-failed";

fn manifest(root: &Path) -> &'static str {
    [
        "pom.xml",
        "build.sbt",
        "build.gradle.kts",
        "build.gradle",
        "build.sc",
        "build.mill",
        ".slopdetector/config.yml",
        ".slopdetector/config.yaml",
        ".aislop/config.yml",
        ".aislop/config.yaml",
    ]
    .into_iter()
    .find(|file| root.join(file).is_file())
    .unwrap_or(".slopdetector/config.yml")
}

fn failure(root: &Path, tool: &str, error: impl std::fmt::Display) -> Diagnostic {
    let mut diagnostic = finding(
        manifest(root),
        FAILED,
        Severity::Error,
        0,
        format!("{tool} did not complete: {error}"),
        "Check JVM configuration, compiled artifacts, and tool availability. Run slopdetector doctor; install tools with slopdetector tools --jvm-security.",
    );
    diagnostic.category = "JVM Security".into();
    diagnostic
}

fn strings<'a>(config: &'a Value, key: &str) -> Vec<&'a str> {
    config[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn validated_input(root: &Path, requested: &str) -> io::Result<PathBuf> {
    if requested.contains(['\n', '\r', '\0']) {
        return Err(invalid(
            "JVM artifact paths cannot contain newline or NUL characters",
        ));
    }
    let raw = Path::new(requested);
    let absolute = if raw.is_absolute() {
        raw.to_owned()
    } else {
        root.join(raw)
    };
    let relative = absolute
        .strip_prefix(root)
        .map_err(|_| invalid("JVM inputs must stay inside the project"))?;
    let mut resolved = root.to_path_buf();
    for item in relative.components() {
        let Component::Normal(segment) = item else {
            if item == Component::CurDir {
                continue;
            }
            return Err(invalid("JVM inputs must stay inside the project"));
        };
        resolved.push(segment);
        if fs::symlink_metadata(&resolved)?.is_symlink() {
            return Err(invalid(
                "JVM inputs must stay inside the project; symlinks are not supported",
            ));
        }
    }
    if resolved.is_dir() {
        validate_tree(&resolved)?;
    }
    Ok(resolved)
}

fn validate_tree(directory: &Path) -> io::Result<Vec<PathBuf>> {
    let mut pending = vec![directory.to_path_buf()];
    let mut jars = Vec::new();
    let mut seen = 0;
    while let Some(path) = pending.pop() {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            seen += 1;
            if seen > 100_000 {
                return Err(invalid(
                    "JVM input tree is too large; configure narrower artifact directories",
                ));
            }
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                return Err(invalid("JVM input trees cannot contain symlinks"));
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.contains(['\n', '\r', '\0']) {
                return Err(invalid(
                    "JVM artifact paths cannot contain newline or NUL characters",
                ));
            }
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() && name.to_ascii_lowercase().ends_with(".jar") {
                jars.push(entry.path());
            }
        }
    }
    Ok(jars)
}

fn read_report(path: &Path) -> io::Result<Value> {
    let info = path.metadata()?;
    if !info.is_file() || info.len() > 64 * 1024 * 1024 {
        return Err(invalid("Expected a JSON report smaller than 64 MiB"));
    }
    serde_json::from_slice(&fs::read(path)?).map_err(|error| invalid(error.to_string()))
}

fn decode_uri(uri: &str) -> io::Result<String> {
    let encoded = uri.strip_prefix("file://").unwrap_or(uri);
    let mut result = Vec::with_capacity(encoded.len());
    let mut index = 0;
    while index < encoded.len() {
        let bytes = encoded.as_bytes();
        if bytes[index] == b'%' {
            let get_hex = |i| bytes.get(i).and_then(|byte| (*byte as char).to_digit(16));
            let (Some(high), Some(low)) = (get_hex(index + 1), get_hex(index + 2)) else {
                return Err(invalid("Invalid source URI in JVM report"));
            };
            result.push(((high << 4) + low) as u8);
            index += 3;
        } else {
            result.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(result).map_err(|_| invalid("Invalid source URI in JVM report"))
}

fn logical_source(
    context: &Context<'_>,
    include: &globset::GlobSet,
    uri: Option<&str>,
) -> io::Result<Option<String>> {
    let fallback = || Some(manifest(context.root).to_owned());
    let Some(uri) = uri else {
        return Ok(fallback());
    };
    let source = decode_uri(uri)?;
    let relative = path_relative(context.root, &source).or_else(|| {
        context
            .root
            .canonicalize()
            .ok()
            .and_then(|root| path_relative(&root, &source))
    });
    let Some(relative) = relative else {
        return Ok(fallback());
    };
    let suffix = format!("/{relative}");
    let candidates: BTreeSet<_> = context
        .project_candidates
        .iter()
        .map(String::as_str)
        .chain(context.project_files.iter().map(|file| file.path.as_str()))
        .filter(|file| *file == relative || file.ends_with(&suffix))
        .collect();
    if candidates.len() != 1 {
        return Ok(fallback());
    }
    let file = candidates
        .into_iter()
        .next()
        .expect("unique source path already checked");
    if !context.config.include.is_empty() && !include.is_match(file) {
        return Ok(None);
    }
    Ok(Some(file.to_owned()))
}

fn spotbugs_report(context: &Context<'_>, data: &Value) -> io::Result<Vec<Diagnostic>> {
    let runs = data["runs"]
        .as_array()
        .filter(|runs| !runs.is_empty())
        .ok_or_else(|| invalid("Expected a SpotBugs SARIF report"))?;
    let include = crate::discovery::matcher(&context.config.include, false);
    let mut findings = Vec::new();
    for run in runs {
        if !run["tool"]["driver"]["name"]
            .as_str()
            .is_some_and(|name| name.to_ascii_lowercase().contains("spotbugs"))
        {
            return Err(invalid("Expected a SpotBugs SARIF report"));
        }
        let items = run["results"]
            .as_array()
            .ok_or_else(|| invalid("SpotBugs SARIF report has no results array"))?;
        for entry in items {
            if matches!(entry["kind"].as_str(), Some("pass" | "notApplicable"))
                || entry["level"] == "none"
                || entry["suppressions"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|item| item["status"] == "accepted"))
            {
                continue;
            }
            let Some(rule) = entry["ruleId"].as_str() else {
                return Err(invalid("SpotBugs result has no rule ID"));
            };
            let Some(message) = entry["message"]["text"]
                .as_str()
                .or_else(|| entry["message"]["markdown"].as_str())
            else {
                return Err(invalid("SpotBugs result has no message"));
            };
            let physical = &entry["locations"][0]["physicalLocation"];
            let Some(file) = logical_source(
                context,
                &include,
                physical["artifactLocation"]["uri"].as_str(),
            )?
            else {
                continue;
            };
            let mapped = file != manifest(context.root);
            let severity = match entry["level"].as_str() {
                Some("error") => Severity::Error,
                Some("note") => Severity::Info,
                _ => Severity::Warning,
            };
            let mut diagnostic = finding(
                file,
                &format!("spotbugs/{rule}"),
                severity,
                if mapped {
                    numeric(&physical["region"], "startLine")
                } else {
                    0
                },
                message,
                "Review the compiled-code finding and its source. Rebuild before rerunning SpotBugs.",
            );
            if mapped {
                diagnostic.column = numeric(&physical["region"], "startColumn");
            }
            diagnostic.category = "JVM Security".into();
            findings.push(diagnostic);
        }
        if run["invocations"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|item| item["executionSuccessful"] == false)
        }) {
            findings.push(failure(
                context.root,
                "SpotBugs",
                "report indicates incomplete analysis",
            ));
        }
    }
    Ok(findings)
}

fn dependency_report(context: &Context<'_>, data: &Value) -> io::Result<Vec<Diagnostic>> {
    let dependencies = data["dependencies"]
        .as_array()
        .ok_or_else(|| invalid("Expected an OWASP Dependency-Check JSON report"))?;
    let mut findings = Vec::new();
    let mut seen = HashSet::new();
    for dependency in dependencies {
        let file = dependency["fileName"]
            .as_str()
            .ok_or_else(|| invalid("Dependency has no artifact filename"))?;
        for item in dependency["vulnerabilities"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let id = item["name"]
                .as_str()
                .ok_or_else(|| invalid("Vulnerability has no advisory ID"))?;
            if !seen.insert((file, id)) {
                continue;
            }
            let severity = item["severity"]
                .as_str()
                .unwrap_or("unknown")
                .to_ascii_lowercase();
            let score = item["cvssv4"]["baseScore"]
                .as_f64()
                .or_else(|| item["cvssv3"]["baseScore"].as_f64())
                .or_else(|| item["cvssv2"]["score"].as_f64())
                .unwrap_or_default();
            let known = matches!(
                severity.as_str(),
                "critical" | "high" | "medium" | "moderate" | "low"
            );
            let level =
                if matches!(severity.as_str(), "critical" | "high") || !known && score >= 7.0 {
                    Severity::Error
                } else {
                    Severity::Warning
                };
            let help: String = item["description"]
                .as_str()
                .unwrap_or("Review the advisory and dependency graph.")
                .chars()
                .take(512)
                .collect();
            let mut diagnostic = finding(
                manifest(context.root),
                "security/vulnerable-dependency",
                level,
                0,
                format!("{id} in JVM dependency {file} ({severity})"),
                format!("Upgrade or remove the resolved dependency. {help}"),
            );
            diagnostic.category = "JVM Dependencies".into();
            findings.push(diagnostic);
        }
    }
    if data["scanInfo"]["analysisExceptions"]
        .as_array()
        .is_some_and(|entries| !entries.is_empty())
    {
        findings.push(failure(
            context.root,
            "Dependency-Check",
            "report contains analysis exceptions",
        ));
    }
    Ok(findings)
}

fn import(
    context: &Context<'_>,
    reports: &[&str],
    parser: fn(&Context<'_>, &Value) -> io::Result<Vec<Diagnostic>>,
) -> Vec<Diagnostic> {
    reports
        .iter()
        .flat_map(|report| {
            let link = validated_input(context.root, report)
                .and_then(|path| read_report(&path))
                .and_then(|data| parser(context, &data));
            link.unwrap_or_else(|error| {
                vec![failure(context.root, &format!("Report {report}"), error)]
            })
        })
        .collect()
}

fn timeout(config: &Value) -> Duration {
    Duration::from_millis(
        config["timeout"]
            .as_u64()
            .unwrap_or(120_000)
            .clamp(1, 3_600_000),
    )
}

fn bytecode(context: &Context<'_>, config: &Value) -> io::Result<Vec<PathBuf>> {
    let specified = strings(config, "bytecode");
    if !specified.is_empty() {
        return specified
            .iter()
            .map(|path| validated_input(context.root, path))
            .collect();
    }
    let mut defaults = [
        "target/classes",
        "build/classes/java/main",
        "build/classes/scala/main",
    ]
    .map(str::to_owned)
    .to_vec();
    if let Ok(entries) = fs::read_dir(context.root.join("target")) {
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("scala-") {
                defaults.push(format!("target/{name}/classes"));
            }
        }
    }
    let mut compiled = Vec::new();
    for path in defaults {
        match validated_input(context.root, &path) {
            Ok(path) if path.is_dir() => compiled.push(path),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(compiled)
}

fn write_list(path: &Path, sources: impl IntoIterator<Item = PathBuf>) -> io::Result<()> {
    let paths = sources
        .into_iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    fs::write(path, paths.join("\n"))
}

fn run_spotbugs(context: &Context<'_>, config: &Value) -> io::Result<Vec<Diagnostic>> {
    if !context.jvm_security {
        return Err(invalid(
            "Live JVM analysis requires the explicit --jvm-security flag",
        ));
    }
    let inputs = bytecode(context, config)?;
    if inputs.is_empty() {
        return Err(invalid(
            "No compiled classes found. Build the trusted project first or configure security.jvm.bytecode.",
        ));
    }
    let executable =
        Tool::available("spotbugs").ok_or_else(|| invalid("SpotBugs executable was not found"))?;
    let temp = tempfile::tempdir()?;
    let report = temp.path().join("spotbugs.sarif");
    let file_list = temp.path().join("targets.txt");
    write_list(&file_list, inputs)?;
    let mut args = vec![
        "-textui".into(),
        "-sarif".into(),
        "-exitcode".into(),
        "-output".into(),
        report.to_string_lossy().into_owned(),
        "-analyzeFromFile".into(),
        file_list.to_string_lossy().into_owned(),
    ];
    if enabled(config, "findSecBugs", true) {
        let plugin = if let Some(path) = config["findSecBugsPlugin"].as_str() {
            validated_input(context.root, path)?
        } else {
            crate::engines::tools::findsecbugs_plugin().ok_or_else(|| {
                invalid("find-sec-bugs is unavailable; configure findSecBugsPlugin")
            })?
        };
        args.extend(["-pluginList".into(), plugin.to_string_lossy().into_owned()]);
    }
    let mut classpath = BTreeSet::new();
    for item in strings(config, "classpath")
        .into_iter()
        .chain(strings(config, "dependencies"))
    {
        let artifact = validated_input(context.root, item)?;
        if artifact.is_dir() {
            classpath.extend(validate_tree(&artifact)?);
        }
        classpath.insert(artifact);
    }
    if !classpath.is_empty() {
        let list = temp.path().join("classpath.txt");
        write_list(&list, classpath)?;
        args.extend([
            "-auxclasspathFromFile".into(),
            list.to_string_lossy().into_owned(),
        ]);
    }
    let reply = executable.run(context.root, args, timeout(config))?;
    let mut findings = spotbugs_report(context, &read_report(&report)?)?;
    if !matches!(reply.status.code(), Some(0 | 1))
        && !findings.iter().any(|entry| entry.rule == FAILED)
    {
        let error = if reply.stderr.trim().is_empty() {
            format!(
                "exit code {} (analysis errors or missing classes)",
                reply.status
            )
        } else {
            reply.stderr
        };
        findings.push(failure(context.root, "SpotBugs", error.trim()));
    }
    Ok(findings)
}

fn run_dependency_check(context: &Context<'_>, config: &Value) -> io::Result<Vec<Diagnostic>> {
    if !context.jvm_security {
        return Err(invalid(
            "Live JVM analysis requires the explicit --jvm-security flag",
        ));
    }
    let executable = Tool::available("dependency-check")
        .ok_or_else(|| invalid("Dependency-Check executable was not found"))?;
    let dependencies = strings(config, "dependencies");
    if dependencies.is_empty() {
        return Err(invalid(
            "Configure security.jvm.dependencies with resolved dependency JARs/directories. Build and resolve dependencies in the trusted project first.",
        ));
    }
    let temp = tempfile::tempdir()?;
    let mut args = [
        "--format",
        "JSON",
        "--out",
        &temp.path().to_string_lossy(),
        "--project",
        "slopdetector-jvm",
        "--disableVersionCheck",
        "--disableNodeAudit",
        "--disableYarnAudit",
        "--disablePnpmAudit",
        "--disableBundleAudit",
        "--disableMSBuild",
    ]
    .map(str::to_owned)
    .to_vec();
    if enabled(config, "updateData", false) {
        args.extend([
            "--nvdDatafeed".into(),
            "https://nvd.nist.gov/feeds/json/cve/2.0/nvdcve-2.0-{0}.json.gz".into(),
        ]);
    } else {
        args.push("--noupdate".into());
    }
    if let Some(data) = config["dataDirectory"].as_str() {
        args.extend([
            "--data".into(),
            context.root.join(data).to_string_lossy().into_owned(),
        ]);
    }
    for source in dependencies {
        args.extend([
            "--scan".into(),
            validated_input(context.root, source)?
                .to_string_lossy()
                .into_owned(),
        ]);
    }
    let reply = executable.run(context.root, args, timeout(config))?;
    if !reply.status.success() {
        return Err(invalid(if reply.stderr.trim().is_empty() {
            format!("Dependency-Check exited with {}", reply.status)
        } else {
            reply.stderr
        }));
    }
    let data = read_report(&temp.path().join("dependency-check-report.json"))?;
    if data["dependencies"].as_array().is_some_and(Vec::is_empty) {
        return Err(invalid(
            "No dependency artifacts were analyzed. Check dependency paths or disable the optional audit for projects without external dependencies.",
        ));
    }
    dependency_report(context, &data)
}

pub(super) fn scan(context: &Context<'_>) -> Vec<Diagnostic> {
    let config = &context.config.security.jvm;
    if config.is_null() {
        return Vec::new();
    }
    let spot_reports = strings(config, "spotbugsReports");
    let dependency_reports = strings(config, "dependencyCheckReports");
    let mut findings = import(context, &spot_reports, spotbugs_report);
    if enabled(config, "spotbugs", false) {
        findings.extend(
            run_spotbugs(context, config)
                .unwrap_or_else(|error| vec![failure(context.root, "SpotBugs", error)]),
        );
    }
    let selected = |names: &[&str]| {
        names.iter().any(|path| {
            path_relative(context.root, path).is_some_and(|path| context.candidates.contains(&path))
        })
    };
    if !context.full_scan && !selected(&spot_reports) {
        findings.retain(|entry| {
            entry.rule == FAILED
                || context
                    .files
                    .iter()
                    .any(|file| file.path == entry.file_path)
        });
    }
    if context.config.security.audit && (audit::scope(context) || selected(&dependency_reports)) {
        findings.extend(import(context, &dependency_reports, dependency_report));
        if enabled(config, "dependencyCheck", false) {
            findings.extend(
                run_dependency_check(context, config)
                    .unwrap_or_else(|error| vec![failure(context.root, "Dependency-Check", error)]),
            );
        }
    }
    let mut seen = HashSet::new();
    findings.retain(|entry| {
        seen.insert((
            entry.rule.clone(),
            entry.file_path.clone(),
            entry.line,
            entry.message.clone(),
        ))
    });
    findings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn rejects_external_and_linked_jvm_artifacts() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("valid.jar"), []).unwrap();
        symlink("/etc/hosts", temp.path().join("link.jar")).unwrap();
        assert!(validated_input(temp.path(), "valid.jar").is_ok());
        assert!(validated_input(temp.path(), "../artifact.jar").is_err());
        assert!(validated_input(temp.path(), "link.jar").is_err());
    }

    #[test]
    fn report_findings_honor_include_after_source_path_mapping() {
        let temp = tempfile::tempdir().unwrap();
        let mut config = crate::config::Config::default();
        config.include.push("src/keep/**".into());
        let candidates = ["src/keep/Safe.java".into(), "src/omit/Omitted.java".into()];
        let context = Context {
            root: temp.path(),
            config: &config,
            files: &[],
            test_files: &[],
            project_files: &[],
            candidates: &candidates,
            project_candidates: &candidates,
            full_scan: true,
            jvm_security: false,
        };
        let results = ["src/omit/Omitted.java", "Omitted.java", "Safe.java"].map(|uri| {
            serde_json::json!({
                "ruleId": "CONTROLLED_FINDING",
                "level": "warning",
                "message": {"text": "Test finding"},
                "locations": [{"physicalLocation": {"artifactLocation": {"uri": uri}}}]
            })
        });
        let report = serde_json::json!({"runs": [{
            "tool": {"driver": {"name": "SpotBugs"}},
            "results": results,
        }]});
        let findings = spotbugs_report(&context, &report).unwrap();
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].file_path, "src/keep/Safe.java");
    }
}
