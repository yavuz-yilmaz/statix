use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::tempdir;

const CONFIG: &str = include_str!("../benchmarks/profiles/core.yml");
const PYTHON: &str = "import json, math\n\ndef parse(text):\n    return json.loads(text)\n";
const REPAIRED: &str = "import json\n\ndef parse(text):\n    return json.loads(text)\n";

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn invoke(root: &Path, args: &[&str]) -> Output {
    let tools = std::env::var_os("SLOPDETECTOR_TEST_TOOL_DIR");
    invoke_with_tools(root, args, tools.as_deref().map(Path::new))
}

fn invoke_with_tools(root: &Path, args: &[&str], tools: Option<&Path>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_slopdetector"));
    command
        .args(args)
        .current_dir(root)
        .env("SLOPDETECTOR_NO_HISTORY", "1")
        .env("AISLOP_NO_TELEMETRY", "1")
        .env("AISLOP_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1")
        .env("RAYON_NUM_THREADS", "2");
    if let Some(tools) = tools {
        command.env("SLOPDETECTOR_TOOL_DIR", tools);
    }
    command.output().expect("run native CLI")
}

fn standard_repo(root: &Path) {
    write(&root.join(".slopdetector/config.yml"), CONFIG);
    write(&root.join("source.py"), PYTHON);
}

fn verify_success(output: &Output) {
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn dry_run_reports_plan_without_creating_files_or_running_checks() {
    let root = tempdir().unwrap();
    standard_repo(root.path());
    let out = invoke(
        root.path(),
        &[
            "fix",
            "--safe",
            "--dry-run",
            "--check",
            "echo skipped > should-not-exist",
        ],
    );
    verify_success(&out);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("Update source.py"));
    assert!(text.contains("Project checks skipped"));
    assert_eq!(
        fs::read_to_string(root.path().join("source.py")).unwrap(),
        PYTHON
    );
    assert!(!root.path().join("should-not-exist").exists());
    assert!(!root.path().join(".slopdetector-fix.lock").exists());
}

#[test]
fn safe_fix_removes_only_the_unused_specifier() {
    let root = tempdir().unwrap();
    standard_repo(root.path());
    let out = invoke(root.path(), &["fix", "--safe"]);
    verify_success(&out);
    assert_eq!(
        fs::read_to_string(root.path().join("source.py")).unwrap(),
        REPAIRED
    );
    assert!(!root.path().join(".slopdetector-fix.lock").exists());
}

#[test]
fn failed_check_rolls_back_only_repair_writes_and_returns_its_status() {
    let root = tempdir().unwrap();
    standard_repo(root.path());
    let out = invoke(
        root.path(),
        &[
            "fix",
            "--safe",
            "--check",
            "echo still here > other.txt && exit 7",
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(7),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read_to_string(root.path().join("source.py")).unwrap(),
        PYTHON
    );
    assert!(root.path().join("other.txt").exists());
    assert!(!root.path().join(".slopdetector-fix.lock").exists());
}

#[test]
fn safe_fix_honors_staged_scope() {
    let root = tempdir().unwrap();
    standard_repo(root.path());
    write(&root.path().join("untouched.py"), PYTHON);
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(root.path())
            .output()
            .unwrap();
        verify_success(&out);
    };
    git(&["init", "-q"]);
    git(&["add", "source.py"]);
    let out = invoke(root.path(), &["fix", "--safe", "--staged"]);
    verify_success(&out);
    assert_eq!(
        fs::read_to_string(root.path().join("source.py")).unwrap(),
        REPAIRED
    );
    assert_eq!(
        fs::read_to_string(root.path().join("untouched.py")).unwrap(),
        PYTHON
    );
}

#[test]
#[ignore = "requires a .NET SDK in SLOPDETECTOR_TEST_TOOL_DIR or PATH"]
fn dotnet_formats_selected_csharp_file_and_preserves_excluded_files() {
    let root = tempdir().unwrap();
    write(
        &root.path().join(".slopdetector/config.yml"),
        concat!(
            "engines:\n  format: true\n  lint: false\n  security: false\n",
            "quality:\n  knip: off\nlint:\n  csharp:\n    projectEvaluation: true\n",
            "exclude: ['src/keep.cs']\n",
        ),
    );
    let source = "class Project{public static int Number( ){return 3;}}\n";
    write(&root.path().join("src/format.cs"), source);
    write(&root.path().join("src/keep.cs"), source);
    let out = invoke(root.path(), &["fix", "--safe"]);
    verify_success(&out);
    let applied = fs::read_to_string(root.path().join("src/format.cs")).unwrap();
    assert!(applied.contains("Number()"), "{applied}");
    assert_eq!(
        fs::read_to_string(root.path().join("src/keep.cs")).unwrap(),
        source
    );
}

#[cfg(unix)]
#[test]
fn pnpm_force_repair_commits_workspace_and_lock_together_or_rolls_back() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempdir().unwrap();
    let tools = tempdir().unwrap();
    write(
        &root.path().join(".slopdetector/config.yml"),
        concat!(
            "engines:\n  format: false\n  lint: false\n  security: true\n",
            "  code-quality: false\n  ai-slop: false\nsecurity:\n  audit: true\n",
        ),
    );
    let lock = root.path().join("pnpm-lock.yaml");
    let workspace = root.path().join("pnpm-workspace.yaml");
    let previous = "packages:\n  'example-only@1.0.0': {}\n";
    write(
        &root.path().join("package.json"),
        "{\"name\":\"sample\",\"version\":\"1.0.0\"}",
    );
    write(&lock, previous);

    let helper = tools.path().join("pnpm");
    write(
        &helper,
        concat!(
            "#!/bin/sh\n",
            "case \"$1\" in\n",
            "  audit) test \"$3\" = '--fix=override' || exit 3; ",
            "printf '%s\\n' 'overrides:' '  example-only: 1.0.1' > pnpm-workspace.yaml ;;\n",
            "  install) test \"$npm_config_ignore_scripts\" = 'true' || exit 4; ",
            "printf '%s\\n' 'packages:' \"  'example-only@1.0.1': {}\" > pnpm-lock.yaml ;;\n",
            "  *) exit 5 ;;\n",
            "esac\n",
        ),
    );
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();

    let out = invoke_with_tools(root.path(), &["fix"], Some(tools.path()));
    verify_success(&out);
    assert_eq!(fs::read_to_string(&lock).unwrap(), previous);
    assert!(!workspace.exists());

    let out = invoke_with_tools(
        root.path(),
        &["fix", "--force", "--check", "exit 11"],
        Some(tools.path()),
    );
    assert_eq!(out.status.code(), Some(11), "{out:?}");
    assert_eq!(fs::read_to_string(&lock).unwrap(), previous);
    assert!(!workspace.exists());

    let out = invoke_with_tools(root.path(), &["fix", "--force"], Some(tools.path()));
    verify_success(&out);
    assert!(
        fs::read_to_string(&lock)
            .unwrap()
            .contains("example-only@1.0.1")
    );
    assert!(
        fs::read_to_string(&workspace)
            .unwrap()
            .contains("example-only: 1.0.1")
    );
}

#[cfg(unix)]
#[test]
fn expo_force_alignment_respects_dry_run_and_rolls_back_on_failed_check() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempdir().unwrap();
    let tools = tempdir().unwrap();
    let path = root.path();
    write(
        &path.join(".slopdetector/config.yml"),
        &format!("{CONFIG}\nlint:\n  expoDoctor: true\n"),
    );
    write(&path.join("node_modules/expo/package.json"), "{}");
    let original = r#"{"dependencies":{"expo":"~53.0.0","@expo/vector-icons":"1"}}"#;
    let original_lock = "{}\n";
    let manifest = path.join("package.json");
    let lock = path.join("package-lock.json");
    write(&manifest, original);
    write(&lock, original_lock);

    let make_tool = |name, script| {
        let file = tools.path().join(name);
        write(&file, script);
        fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
    };
    make_tool(
        "expo-doctor",
        concat!(
            "#!/bin/sh\n",
            "grep -q '~53.0.0' package.json || exit 0\n",
            "printf '%s\\n' 'Possible issues detected:' '✖ Check installed versions' ",
            "'The package \"@expo/vector-icons\" should not be installed directly' '1 checks failed'\n",
            "exit 1\n",
        ),
    );
    make_tool(
        "npm",
        concat!(
            "#!/bin/sh\n",
            "test \"$*\" = 'uninstall -- @expo/vector-icons' || exit 3\n",
            "printf '%s\\n' '{\"uninstalled\":true}' > package-lock.json\n",
        ),
    );
    make_tool(
        "npx",
        concat!(
            "#!/bin/sh\n",
            "test \"$*\" = '--yes expo install --fix' || exit 4\n",
            "grep -q uninstalled package-lock.json || exit 5\n",
            "printf '%s\\n' '{\"dependencies\":{\"expo\":\"~53.0.1\"}}' > package.json\n",
            "printf '%s\\n' '{\"aligned\":true}' > package-lock.json\n",
        ),
    );

    let run = |args: &[&str]| invoke_with_tools(path, args, Some(tools.path()));
    let unchanged = || {
        assert_eq!(fs::read_to_string(&manifest).unwrap(), original);
        assert_eq!(fs::read_to_string(&lock).unwrap(), original_lock);
    };
    verify_success(&run(&["fix"]));
    unchanged();
    let dry_run = run(&["fix", "--force", "--dry-run"]);
    verify_success(&dry_run);
    assert!(String::from_utf8_lossy(&dry_run.stdout).contains("Review Expo dependency alignment"));
    unchanged();

    let failed = run(&["fix", "--force", "--check", "exit 13"]);
    assert_eq!(failed.status.code(), Some(13), "{failed:?}");
    unchanged();

    let applied = run(&["fix", "--force"]);
    verify_success(&applied);
    assert!(fs::read_to_string(manifest).unwrap().contains("~53.0.1"));
    assert!(fs::read_to_string(lock).unwrap().contains("aligned"));
}
