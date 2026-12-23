use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

const CORE: &str = include_str!("../benchmarks/profiles/core.yml");
const ISSUE: &str =
    "export function read(input: unknown) {\n  const value = input as any;\n  return value;\n}\n";
const CLEAN: &str = "export function read(input: unknown) {\n  return input;\n}\n";

fn write(root: &Path, path: &str, data: impl AsRef<[u8]>) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

fn fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    write(root.path(), ".statix/config.yml", CORE);
    write(root.path(), "sample.ts", ISSUE);
    root
}

fn cli(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_statix"));
    command
        .current_dir(root)
        .env("CI", "true")
        .env("RAYON_NUM_THREADS", "2");
    command
}

fn run(root: &Path, args: &[&str]) -> Output {
    cli(root).args(args).output().unwrap()
}

fn run_input(root: &Path, args: &[&str], input: &str) -> Output {
    let mut child = cli(root)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn json_output(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&output.stderr)))
}

#[test]
fn baseline_accepts_relocated_finding_and_prunes_after_a_fix() {
    let root = fixture();
    write(
        root.path(),
        ".statix/config.yml",
        format!("{CORE}\nci:\n  baseline: .statix/ci-baseline.json\n"),
    );
    let exit = run(root.path(), &["baseline", "write"]);
    assert!(
        exit.status.success(),
        "{}",
        String::from_utf8_lossy(&exit.stderr)
    );
    write(root.path(), "sample.ts", format!("\n{ISSUE}"));
    let gate = run(root.path(), &["ci"]);
    assert!(gate.status.success());
    let report = json_output(&gate);
    assert_eq!(report["baseline"]["accepted"], 1);
    assert_eq!(report["diagnostics"][0]["baselined"], true);
    assert_eq!(report["diagnostics"][0]["line"], 3);
    write(root.path(), "sample.ts", CLEAN);
    assert!(run(root.path(), &["baseline", "prune"]).status.success());
    let baseline: Value =
        serde_json::from_slice(&fs::read(root.path().join(".statix/ci-baseline.json")).unwrap())
            .unwrap();
    assert_eq!(baseline["entries"], json!([]));
}

#[test]
fn mcp_lists_tools_scans_and_confines_project_paths() {
    let root = fixture();
    let input = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"statix_scan","arguments":{}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"statix_scan","arguments":{"path":".."}}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"statix_why","arguments":{"rule_id":"ai-slop/unsafe-type-assertion"}}}),
    ].into_iter().map(|message| format!("{message}\n")).collect::<String>();
    let output = run_input(root.path(), &["mcp"], &input);
    assert!(output.status.success());
    let result = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(result[0]["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(result[0]["result"]["serverInfo"]["name"], "statix");
    let names = result[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        ["statix_scan", "statix_fix", "statix_why", "statix_baseline",]
    );
    assert_eq!(
        result[2]["result"]["structuredContent"]["findings"][0]["rule"],
        "ai-slop/unsafe-type-assertion"
    );
    assert_eq!(result[3]["result"]["isError"], true);
    let rule = &result[4]["result"]["structuredContent"];
    assert_eq!(rule["id"], "ai-slop/unsafe-type-assertion");
    assert_eq!(
        rule["docs"],
        "https://github.com/yavuz-yilmaz/slopdetector#kurallar"
    );
}

#[test]
fn init_names_new_files_without_shadowing_existing_configuration() {
    let root = tempfile::tempdir().unwrap();
    let output = run(root.path(), &["init", ".", "--ci"]);
    assert!(output.status.success());
    assert!(root.path().join(".statix/config.yml").is_file());
    assert!(root.path().join(".statix/rules.yml").is_file());
    let workflow = fs::read_to_string(root.path().join(".github/workflows/statix.yml")).unwrap();
    assert!(workflow.contains("- run: statix ci"));
    assert!(workflow.contains("the statix Git repository URL"));

    let legacy = tempfile::tempdir().unwrap();
    write(legacy.path(), ".aislop/config.yml", CORE);
    write(legacy.path(), ".statix/history.jsonl", "");
    let output = run(legacy.path(), &["init"]);
    assert!(output.status.success());
    assert_eq!(
        fs::read_to_string(legacy.path().join(".aislop/config.yml")).unwrap(),
        CORE
    );
    assert!(legacy.path().join(".aislop/rules.yml").is_file());
    assert!(!legacy.path().join(".statix/config.yml").exists());
}

#[test]
fn claude_hook_install_is_idempotent_and_preserves_a_user_hook() {
    let root = fixture();
    let original = json!({"hooks":{"PostToolUse":[{"matcher":"Write","hooks":[{"type":"command","command":"echo mine"}]}]}});
    let location = root.path().join(".claude/settings.json");
    let mut previous = original.clone();
    previous["hooks"]["PostToolUse"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "matcher":"Edit|Write|MultiEdit",
            "hooks":[{"type":"command","command":"aisloprust hook claude","__aisloprust":true}]
        }));
    write(root.path(), ".claude/settings.json", previous.to_string());
    write(
        root.path(),
        ".claude/CLAUDE.md",
        "# User rules\n\n<!-- aisloprust:begin -->\nRun `aisloprust scan`.\n<!-- aisloprust:end -->\n",
    );
    let install = &["hook", "install", "--claude", "--quality-gate"];
    for _ in 0..2 {
        assert!(run(root.path(), install).status.success());
    }
    let settings: Value = serde_json::from_slice(&fs::read(&location).unwrap()).unwrap();
    assert_eq!(
        settings["hooks"]["PostToolUse"].as_array().unwrap().len(),
        2
    );
    assert_eq!(settings["hooks"]["Stop"].as_array().unwrap().len(), 1);
    assert_eq!(
        settings["hooks"]["PostToolUse"][1]["hooks"][0]["command"],
        "statix hook claude"
    );
    let rules = fs::read_to_string(root.path().join(".claude/CLAUDE.md")).unwrap();
    assert!(rules.starts_with("# User rules\n"));
    assert!(rules.contains("`statix scan --changes`"));
    assert!(!rules.contains("aisloprust"));
    let response = run_input(
        root.path(),
        &["hook", "claude"],
        &format!(
            "{}\n",
            json!({
                "cwd":root.path(),"tool_input":{"file_path":"sample.ts"}
            })
        ),
    );
    assert!(response.status.success());
    assert!(
        json_output(&response)["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("unsafe-type-assertion")
    );
    assert!(
        run(root.path(), &["hook", "uninstall", "--claude"])
            .status
            .success()
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(location).unwrap()).unwrap(),
        original
    );
}

#[test]
fn sarif_locations_are_one_based() {
    let root = fixture();
    let output = run(root.path(), &["scan", "--sarif"]);
    let report = json_output(&output);
    assert_eq!(report["version"], "2.1.0");
    assert_eq!(
        report["runs"][0]["results"][0]["ruleId"],
        "ai-slop/unsafe-type-assertion"
    );
    let location = &report["runs"][0]["results"][0]["locations"][0]["physicalLocation"];
    assert_eq!(location["artifactLocation"]["uri"], "sample.ts");
    assert_eq!(location["region"]["startColumn"], 1);
}

#[cfg(unix)]
#[test]
fn agent_fixes_in_an_isolated_worktree_and_applies_only_on_request() {
    use std::os::unix::fs::PermissionsExt;
    let root = fixture();
    let bin = tempfile::tempdir().unwrap();
    let fake = "#!/bin/sh\ncat > sample.ts <<'CODE'\nexport function read(input: unknown) {\n  return input;\n}\nCODE\nprintf '%s\\n' '{\"event\":\"done\"}'\n";
    write(bin.path(), "codex", fake);
    fs::set_permissions(bin.path().join("codex"), fs::Permissions::from_mode(0o755)).unwrap();
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "sample@example.invalid"],
        &["config", "user.name", "Test"],
        &["add", "."],
        &["commit", "-qm", "fixture"],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(root.path())
                .status()
                .unwrap()
                .success()
        );
    }
    let paths = std::env::join_paths(
        std::iter::once(bin.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let result = cli(root.path())
        .env("PATH", paths)
        .args([
            "agent",
            "--provider",
            "codex",
            "--target-score",
            "100",
            "--max-turns",
            "1",
            "--no-fix",
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        fs::read_to_string(root.path().join("sample.ts")).unwrap(),
        ISSUE
    );
    let shown = run(root.path(), &["agent", "show"]);
    assert_eq!(json_output(&shown)["status"], "verified");
    let applied = run(root.path(), &["agent", "apply", "--yes"]);
    assert!(
        applied.status.success(),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    assert_eq!(
        fs::read_to_string(root.path().join("sample.ts")).unwrap(),
        CLEAN
    );
}

#[cfg(target_os = "linux")]
#[test]
fn background_monitor_uses_a_tracked_linux_process() {
    use std::thread;
    use std::time::{Duration, Instant};

    let root = fixture();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(root.path())
            .status()
            .unwrap()
            .success()
    );
    let start = run(
        root.path(),
        &["agent", "monitor", "--background", "--interval", "100"],
    );
    assert!(
        start.status.success(),
        "{}",
        String::from_utf8_lossy(&start.stderr)
    );
    let message = String::from_utf8(start.stdout).unwrap();
    let id = message.split_whitespace().next().unwrap();
    let stop_after = Instant::now() + Duration::from_secs(8);
    let mut live = false;
    while Instant::now() < stop_after {
        let response = run(root.path(), &["agent", "monitor", "show", id]);
        if response.status.success() && json_output(&response)["running"] == true {
            live = true;
            break;
        }
        thread::sleep(Duration::from_millis(40));
    }
    let stopped = run(root.path(), &["agent", "monitor", "stop", id]);
    assert!(live);
    assert!(
        stopped.status.success(),
        "{}",
        String::from_utf8_lossy(&stopped.stderr)
    );
    let stop_after = Instant::now() + Duration::from_secs(8);
    while Instant::now() < stop_after {
        let response = run(root.path(), &["agent", "monitor", "show", id]);
        if response.status.success() && json_output(&response)["running"] == false {
            return;
        }
        thread::sleep(Duration::from_millis(40));
    }
    panic!("monitor {id} remained alive after stop")
}

#[test]
fn scope_explanation_keeps_gitignore_and_dependency_directories_separate() {
    let root = fixture();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(root.path())
            .status()
            .unwrap()
            .success()
    );
    write(root.path(), ".gitignore", "tmp.py\n");
    write(root.path(), "tmp.py", "print(1)");
    write(
        root.path(),
        "node_modules/dependency/src.ts",
        "var packageId = 1;",
    );
    write(root.path(), "types.d.ts", "declare const seed: number;");
    let output = run(root.path(), &["scan", "--json", "--explain-scope"]);
    let report = json_output(&output);
    assert_eq!(report["skippedDirectories"]["count"], 2);
    assert_eq!(report["counts"]["production"], 2);
    assert_eq!(report["counts"]["declaration"], 1);
    let ignored = report["exclusions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|group| group["reason"] == "gitignore")
        .unwrap();
    assert_eq!(ignored["examples"], json!(["tmp.py"]));
}

#[test]
fn statix_reads_legacy_config_and_ignore_file() {
    let root = tempfile::tempdir().unwrap();
    write(root.path(), ".slopdetector/config.yml", CORE);
    write(root.path(), ".slopdetectorignore", "ignored.ts\n");
    write(root.path(), "ignored.ts", ISSUE);
    write(root.path(), "sample.ts", ISSUE);
    let report = json_output(&run(root.path(), &["scan", "--json"]));
    assert_eq!(report["coverage"]["supportedFiles"], 1);
    assert_eq!(report["engines"].as_object().unwrap().len(), 2);
    assert_eq!(report["diagnostics"][0]["filePath"], "sample.ts");
}
