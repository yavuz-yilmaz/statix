use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::report::{VERSION, write_json};
use crate::scan::{self, Options};
use crate::scoring::{self, CATALOGUE};

use super::{FixOptions, fix};

pub fn mcp(input: impl BufRead, out: &mut impl Write) -> Result<i32> {
    let root = std::env::current_dir()?.canonicalize()?;
    for line in input.lines() {
        let line = line?;
        let request: Value = match serde_json::from_str(&line) {
            Ok(request) => request,
            Err(error) => {
                write_error(out, Value::Null, -32700, &error.to_string())?;
                continue;
            }
        };
        let Some(id) = request.get("id").cloned() else {
            continue;
        };
        let Some(method) = request["method"].as_str() else {
            write_error(out, id, -32600, "Invalid JSON-RPC method")?;
            continue;
        };
        if !matches!(method, "initialize" | "ping" | "tools/list" | "tools/call") {
            write_error(out, id, -32601, "Method not found")?;
            continue;
        }
        let params = &request["params"];
        match dispatch(&root, method, params) {
            Ok(result) => write_json(
                &json!({"jsonrpc":"2.0", "id":id, "result":result}),
                &mut *out,
            )?,
            Err(error) => write_error(out, id, -32603, &format!("{error:#}"))?,
        }
        out.flush()?;
    }
    Ok(0)
}

fn write_error(out: &mut impl Write, id: Value, code: i32, message: &str) -> Result<()> {
    write_json(
        &json!({"jsonrpc":"2.0", "id":id,"error":{"code":code,"message":message}}),
        &mut *out,
    )?;
    out.flush()?;
    Ok(())
}

fn dispatch(root: &Path, method: &str, params: &Value) -> Result<Value> {
    match method {
        "initialize" => Ok(json!({
            "protocolVersion": params["protocolVersion"].as_str().filter(|v| matches!(*v, "2024-11-05" | "2025-03-26" | "2025-06-18")).unwrap_or("2025-06-18"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "slopdetector", "version": VERSION}
        })),
        "ping" => Ok(json!({})),
        "tools/list" => {
            let path = json!({"type":"string","description":"Project directory relative to the server's working directory"});
            Ok(json!({"tools": [
                {"name":"slopdetector_scan","description":"Scan code quality and show the top findings",
                 "inputSchema":{"type":"object","properties":{"path":path}}},
                {"name":"slopdetector_fix","description":"Apply supported mechanical fixes in the requested project directory",
                 "inputSchema":{"type":"object","properties":{"path":path,"force":{"type":"boolean"}}}},
                {"name":"slopdetector_why","description":"Explain a diagnostic rule",
                 "inputSchema":{"type":"object","properties":{"rule_id":{"type":"string"}},"required":["rule_id"]}},
                {"name":"slopdetector_baseline","description":"Read the stored hook baseline score for a project",
                 "inputSchema":{"type":"object","properties":{"path":path}}}
            ]}))
        }
        "tools/call" => {
            let name = params["name"].as_str().context("missing MCP tool name")?;
            let arguments = &params["arguments"];
            let (response, is_error) = match tool(root, name, arguments) {
                Ok(response) => (response, false),
                Err(error) => (json!({"error": format!("{error:#}")}), true),
            };
            Ok(json!({
                "content": [{"type":"text","text":serde_json::to_string(&response)?}],
                "structuredContent": response,
                "isError": is_error,
            }))
        }
        _ => bail!("method not found"),
    }
}

fn tool(root: &Path, name: &str, args: &Value) -> Result<Value> {
    let action = name
        .strip_prefix("slopdetector_")
        .or_else(|| name.strip_prefix("aislop_"));
    if action == Some("why") {
        let rule = args["rule_id"].as_str().context("rule_id is required")?;
        return Ok(json!({
            "id": rule, "engine": rule.split_once('/').map_or("unknown", |(engine, _)| engine),
            "description": CATALOGUE.labels.get(rule), "scoreImpact": scoring::impact(rule),
            "docs": format!("https://scanaislop.com/patterns#{}", rule.rsplit('/').next().unwrap_or(rule)),
        }));
    }
    let project = confined_path(root, args["path"].as_str())?;
    if action == Some("baseline") {
        let path = crate::config::project_file(&project, super::hooks::BASELINE);
        return Ok(match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({"exists":false}),
            Err(error) => return Err(error.into()),
        });
    }
    let prepared = scan::prepare(&project, Options::default())?;
    let before = prepared.run();
    let mut fix_meta = None;
    let result = if action == Some("fix") {
        let mut log = Vec::new();
        let code = fix(
            &project,
            FixOptions {
                mode: crate::discovery::Mode::Full,
                dry_run: false,
                safe: false,
                force: args["force"].as_bool().unwrap_or(false),
                prompt: false,
                checks: Vec::new(),
                run_checks: false,
                check_timeout_ms: None,
            },
            &mut log,
        )?;
        let after = scan::prepare(&project, Options::default())?.run();
        fix_meta = Some(json!({
            "ok": code == 0, "exitCode": code, "fixed": before.diagnostics().count().saturating_sub(after.diagnostics().count()),
            "scoreBefore": before.score(), "scoreAfter": after.score(),
            "delta": before.score().zip(after.score()).map(|(before, after)| after - before),
        }));
        after
    } else {
        ensure!(action == Some("scan"), "unknown MCP tool {name}");
        before
    };
    let envelope = result.json();
    let totals = result.summary();
    let diagnostics = envelope["diagnostics"]
        .as_array()
        .context("missing findings in report")?;
    let findings = diagnostics.iter().take(25).map(|finding| json!({
        "file": finding["filePath"], "line": finding["line"], "column": finding["column"],
        "rule": finding["rule"], "severity": finding["severity"], "message": finding["message"],
        "assessment": finding["assessment"], "fixable": finding["fixable"], "help": finding["help"],
    })).collect::<Vec<_>>();
    let mut reply = fix_meta.unwrap_or_else(|| json!({
        "score": result.score(), "fileCount": result.coverage.supported_files,
        "languages": prepared.scope.languages(), "frameworks": crate::discovery::frameworks(&prepared.root), "qualityGate": {
            "failBelow": prepared.config.ci.fail_below, "passed": prepared.exit_code(&result) == 0,
            "errorCount": totals.errors
        }
    }));
    reply["counts"] = json!({"error": totals.errors, "warning": totals.warnings, "fixable": totals.fixable, "total": diagnostics.len()});
    reply["findings"] = json!(findings);
    reply["findingAssessment"] = envelope["findingAssessment"].clone();
    reply["elided"] = json!(diagnostics.len().saturating_sub(25));
    Ok(reply)
}

fn confined_path(root: &Path, input: Option<&str>) -> Result<PathBuf> {
    let path = root.join(input.unwrap_or(".")).canonicalize()?;
    ensure!(
        path.starts_with(root) && path.is_dir(),
        "MCP path must be a directory within {}",
        root.display()
    );
    Ok(path)
}
