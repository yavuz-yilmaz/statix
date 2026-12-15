use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::tempdir;

const GOLDEN: &str = include_str!("../benchmarks/fixtures/golden-expected.json");
const SCAN_CONFIG: &str = include_str!("../benchmarks/profiles/core.yml");

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn invoke(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_slopdetector"))
        .args(args)
        .current_dir(root)
        .env("SLOPDETECTOR_NO_HISTORY", "1")
        .env("AISLOP_NO_TELEMETRY", "1")
        .env("AISLOP_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1")
        .env("RAYON_NUM_THREADS", "2")
        .output()
        .expect("run native CLI")
}

fn parse(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "expected one JSON report: {error}\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn collect(base: &Path, directory: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for item in fs::read_dir(directory).unwrap() {
            let item = item.unwrap();
            let path = item.path();
            if item.file_type().unwrap().is_dir() {
                collect(base, &path, files);
            } else {
                files.insert(
                    path.strip_prefix(base).unwrap().to_path_buf(),
                    fs::read(&path).unwrap(),
                );
            }
        }
    }

    let mut files = BTreeMap::new();
    collect(root, root, &mut files);
    files
}

fn normalize(report: &mut Value) {
    let fields = report.as_object_mut().unwrap();
    fields.remove("version");
    fields.remove("cliVersion");
    fields["summary"].as_object_mut().unwrap().remove("elapsed");
    for engine in fields["engines"].as_object_mut().unwrap().values_mut() {
        engine.as_object_mut().unwrap().remove("elapsed");
    }
    fields["diagnostics"]
        .as_array_mut()
        .unwrap()
        .sort_by(|a, b| {
            a["filePath"]
                .as_str()
                .cmp(&b["filePath"].as_str())
                .then_with(|| a["line"].as_u64().cmp(&b["line"].as_u64()))
                .then_with(|| a["column"].as_u64().cmp(&b["column"].as_u64()))
                .then_with(|| a["rule"].as_str().cmp(&b["rule"].as_str()))
                .then_with(|| a["message"].as_str().cmp(&b["message"].as_str()))
        });
}

#[test]
fn golden_mixed_project_matches_upstream_scan_report() {
    let root = tempdir().unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("benchmarks/fixtures/golden");
    let source = snapshot(&fixture);
    for (name, contents) in &source {
        let output = root.path().join(name);
        fs::create_dir_all(output.parent().unwrap()).unwrap();
        fs::write(output, contents).unwrap();
    }

    let output = invoke(root.path(), &["scan", "--json"]);
    assert_eq!(snapshot(root.path()), source, "scan modified fixture");
    let mut actual = parse(&output);
    normalize(&mut actual);
    let expected: Value = serde_json::from_str(GOLDEN).unwrap();
    assert_eq!(
        output.status.code(),
        Some(expected["exitCode"].as_i64().unwrap() as i32)
    );
    for (key, value) in expected["report"].as_object().unwrap() {
        assert_eq!(&actual[key], value, "upstream report property {key}");
    }
    assert_eq!(
        actual.as_object().unwrap().len(),
        expected["report"].as_object().unwrap().len()
    );
}

#[test]
fn unsupported_source_withholds_a_project_score() {
    let root = tempdir().unwrap();
    write(&root.path().join(".slopdetector/config.yml"), SCAN_CONFIG);
    write(&root.path().join("App.swift"), "let number = 3\n");

    let output = invoke(root.path(), &["scan", "--json"]);
    let report = parse(&output);
    assert!(report["score"].is_null());
    assert_eq!(report["scoreable"], false);
    assert_eq!(report["coverage"]["supportedFiles"], 0);
    assert_eq!(report["coverage"]["unsupportedFiles"], 1);
    assert_eq!(report["diagnostics"].as_array().unwrap().len(), 0);
}

#[test]
fn ci_reports_failing_score_then_passes_after_warning_is_removed() {
    let root = tempdir().unwrap();
    write(
        &root.path().join(".slopdetector/config.yml"),
        &format!("{SCAN_CONFIG}\nci:\n  failBelow: 100\n"),
    );
    let code = root.path().join("code.ts");
    write(
        &code,
        "export function read(input: unknown) {\n  const value = input as any;\n  return value;\n}\n",
    );
    let failed = invoke(root.path(), &["ci"]);
    let report = parse(&failed);
    assert_eq!(failed.status.code(), Some(1));
    assert_eq!(report["summary"]["errors"], 0);
    assert!(report["score"].as_u64().unwrap() < 100);
    assert_eq!(
        report["diagnostics"][0]["rule"],
        "ai-slop/unsafe-type-assertion"
    );

    write(
        &code,
        "export function read(input: unknown) {\n  return typeof input === 'string' ? input : '';\n}\n",
    );
    let passed = invoke(root.path(), &["ci"]);
    let report = parse(&passed);
    assert_eq!(passed.status.code(), Some(0));
    assert_eq!(report["score"], 100);
    assert_eq!(report["diagnostics"].as_array().unwrap().len(), 0);
}

#[test]
fn explain_scope_does_not_run_detectors_and_handles_filters() {
    let root = tempdir().unwrap();
    write(&root.path().join(".slopdetector/config.yml"), SCAN_CONFIG);
    write(&root.path().join("src/a.ts"), "export const test = true;\n");
    write(&root.path().join("src/ignore.py"), "assert True\n");
    write(&root.path().join("src/view.kt"), "val test = true\n");

    let output = invoke(
        root.path(),
        &["scan", "--json", "--explain-scope", "--include", "**/*.ts"],
    );
    let value = parse(&output);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(value["scanMode"], "full");
    assert_eq!(value["counts"]["production"], 1);
    assert!(value.get("diagnostics").is_none());
}

#[test]
fn parallel_files_keep_export_warnings_and_imports_in_scan_order() {
    let root = tempdir().unwrap();
    write(&root.path().join(".slopdetector/config.yml"), SCAN_CONFIG);
    write(
        &root.path().join("a.ts"),
        "export type Foo = number;\nexport interface Bar {}\n",
    );
    write(
        &root.path().join("b.ts"),
        concat!(
            "import { unused } from './a';\n",
            "function one(x: number) { return Number(x); }\n",
            "export type Foo = number;\n",
            "export interface Bar {}\n",
            "function two(y: string) { return String(y); }\n",
            "export type Foo = number;\n",
        ),
    );
    write(&root.path().join("c.ts"), "export type Foo = number;\n");
    write(&root.path().join("x.test.ts"), "expect(true).toBe(true);\n");
    let output = invoke(root.path(), &["scan", "--json"]);
    let report = parse(&output);
    let diagnostics = report["diagnostics"].as_array().unwrap();
    let actual: Vec<_> = diagnostics
        .iter()
        .map(|item| {
            if item["rule"] == "ai-slop/duplicate-type-declaration" {
                assert!(item["help"].as_str().unwrap().contains("a.ts"));
            }
            (
                item["filePath"].as_str().unwrap(),
                item["line"].as_u64().unwrap(),
                item["rule"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        actual,
        [
            ("b.ts", 2, "ai-slop/thin-wrapper"),
            ("b.ts", 5, "ai-slop/thin-wrapper"),
            ("b.ts", 2, "ai-slop/redundant-type-coercion"),
            ("b.ts", 3, "ai-slop/duplicate-type-declaration"),
            ("b.ts", 4, "ai-slop/duplicate-type-declaration"),
            ("b.ts", 5, "ai-slop/redundant-type-coercion"),
            ("b.ts", 6, "ai-slop/duplicate-type-declaration"),
            ("c.ts", 1, "ai-slop/duplicate-type-declaration"),
            ("x.test.ts", 1, "ai-slop/tautological-test"),
            ("b.ts", 1, "ai-slop/unused-import"),
        ]
    );
}
