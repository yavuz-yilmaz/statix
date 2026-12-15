#!/usr/bin/env python3
"""Compare two Rust release binaries on identical pinned projects and scaling cases."""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import statistics
import tempfile

import run


def stress_cases(root):
    def setup(name):
        target = root / name
        (target / ".aislop").mkdir(parents=True)
        shutil.copyfile(run.HERE / "profiles/core.yml", target / ".aislop/config.yml")
        return target

    chain = setup("chain")
    (chain / "routes.js").write_text(
        "router\n"
        + "".join(f"  .get('/v1/r{i}', handlers.route{i})\n" for i in range(6000))
        + "  .get('/v1/a', handlers.other)\n" * 5 + ";\n"
    )
    yield chain, "JavaScript"

    go = setup("go")
    for i in range(100):
        lookup = 'func lookup(key int) (string, bool) { return "", false }\n' if i == 0 else ""
        (go / f"feature{i}.go").write_text("package features\n" + lookup + "".join(
            f"func feature{i}_{j}() string {{\n    value, _ := lookup({j})\n    return value\n}}\n"
            for j in range(12)
        ))
    yield go, "Go"

    python = setup("python")
    (python / "dispatch.py").write_text(
        'def dispatch(tag):\n    if tag == "a":\n        return 0\n'
        + "".join(f'    elif tag == "cmd{i}":\n        return {i}\n' for i in range(2500))
    )
    yield python, "Python"

    css = setup("css")
    (css / "entry.js").write_text("export const answer = 42;\n")
    (css / "theme.css").write_text("".join(f".component{i} {{ color: black }}\n" for i in range(5000)))
    for page in range(8):
        (css / f"page{page}.html").write_text(
            '<section class="primary">A line of text in a paragraph.</section>\n' * 10000
            + "".join(f'<p class="component{i}"></p>\n' for i in range(page, 5000, 8))
        )
    yield css, "JavaScript"

    baseline = setup("baseline")
    (baseline / "feature.rs").write_text("".join(
        f"pub fn item_{i}() -> usize {{ {i} }}\n" for i in range(2400)
    ))
    with (baseline / ".aislop/config.yml").open("a") as config:
        config.write("ci:\n  baseline: .aislop/ci-baseline.json\n")
    entries = [
        {"rule": "ai-slop/rust-non-test-unwrap", "engine": "ai-slop", "file": "feature.rs",
         "count": 1, "fingerprint": hashlib.sha256(f"source{i}.unwrap();".encode()).hexdigest()[:16]}
        for i in range(1600)
    ]
    (baseline / ".aislop/ci-baseline.json").write_text(json.dumps({"version": 1, "entries": entries}))
    yield baseline, "Rust"


def comparable(result):
    def without_time(fields):
        return {key: value for key, value in fields.items() if key != "elapsed"}

    report = result.report.copy()
    report["summary"] = without_time(report["summary"])
    report["engines"] = {name: without_time(fields) for name, fields in report["engines"].items()}
    # Oxlint can emit files in different orders, even for the same binary.
    findings = report["diagnostics"]
    lint = [d for d in findings if d["engine"] == "lint"]
    if lint:
        ordered = iter(sorted(lint, key=lambda d: json.dumps(d, sort_keys=True)))
        report["diagnostics"] = [next(ordered) if d["engine"] == "lint" else d for d in findings]
    return result.status, result.stderr, report


def measure(target, language, profile, binaries, env, args):
    digest = run.source_digest(target)
    samples = {key: [] for key in binaries}
    reference = None
    for i in range(args.warmups + args.runs):
        for key in (reversed(binaries) if i % 2 else binaries):
            result = run.scan([str(binaries[key])], target, {"language": language}, env, 120)
            if error := run.timing_eligibility(result, target, profile):
                raise RuntimeError(f"{target.name} ({key}) {error}")
            current = comparable(result)
            if reference is None:
                reference = current
            elif reference != current:
                raise RuntimeError(f"{target.name} ({key}) report or exit status changed on run {i + 1}")
            if i >= args.warmups:
                samples[key].append(round(result.elapsed_ms, 3))
    if digest != run.source_digest(target):
        raise RuntimeError(f"{target.name} sources changed during the scan")
    old, new = (statistics.median(samples[key]) for key in ("before", "after"))
    print(f"{target.parent.name}/{target.name}  {old:.2f} ms → {new:.2f} ms  {old/new:.2f}×", flush=True)
    return {
        "case": f"{target.parent.name}/{target.name}", "sourceSha256": digest,
        "files": result.report["summary"]["files"], "score": result.report["score"],
        "diagnostics": len(result.report["diagnostics"]), "exitCode": result.status, "samplesMs": samples,
        "beforeMedianMs": old, "afterMedianMs": new, "speedup": round(old / new, 3),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--before", type=Path, required=True)
    parser.add_argument("--after", type=Path, default=run.ROOT / "target/release/slopdetector")
    parser.add_argument("--work-dir", type=Path, default=run.HERE / ".work")
    parser.add_argument("--profile", action="append", choices=["core", "extended", "stress"])
    parser.add_argument("--warmups", type=int, default=2)
    parser.add_argument("--runs", type=int, default=7)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    if args.warmups < 0 or args.runs <= 0:
        parser.error("Use a nonnegative warmup count and at least one measured run")
    profiles = args.profile or ["core", "stress"]
    binaries = {"before": args.before.resolve(), "after": args.after.resolve()}
    work = args.work_dir.resolve()
    cases = []
    report = {
        "binariesSha256": {k: hashlib.sha256(p.read_bytes()).hexdigest() for k, p in binaries.items()},
        "warmups": args.warmups, "runs": args.runs, "rayonThreads": 4, "cases": cases,
    }
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        original = work / "original"
        ruff = None
        if "extended" in profiles:
            work.mkdir(parents=True, exist_ok=True)
            original = run.ensure_original(run.ROOT.parent / "aislop", work)
            ruff = run.ensure_ruff(work)
        env = run.scan_environment(root, original, ruff, 4)
        for profile in dict.fromkeys(profiles):
            if profile == "stress":
                for target, language in stress_cases(root / profile):
                    cases.append(measure(target, language, "core", binaries, env, args))
                continue
            for project in json.loads((run.HERE / "projects.json").read_text()):
                if profile == "extended" and not project["extended"]:
                    continue
                target = root / profile / project["name"]
                run.archive_target(project, run.ensure_snapshot(project, work), target)
                (target / ".aislop").mkdir()
                shutil.copyfile(run.HERE / "profiles" / f"{profile}.yml", target / ".aislop/config.yml")
                cases.append(measure(target, project["language"], profile, binaries, env, args))
    if args.output:
        run.save_json(args.output, report)


if __name__ == "__main__":
    main()
