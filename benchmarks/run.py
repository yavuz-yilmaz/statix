#!/usr/bin/env python3
"""Compare scan times, scores and JSON reports from Aislop and statix."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import platform
import shlex
import shutil
import signal
import statistics
import subprocess
import sys
import tarfile
import time


HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
ORIGINAL_COMMIT = "8b057f5a577a66e4a913ba572f22f723b5a8a784"
RUFF_VERSION = "0.14.8"
PROFILES = {
    "core": {"code-quality", "ai-slop"},
    "extended": {"format", "lint", "code-quality", "ai-slop", "security"},
}
PARALLEL_DOWNLOADS = 4
CODE_GLOBS = {
    "Go": "**/*.go",
    "Python": "**/*.py",
    "Rust": "**/*.rs",
}
# The CLI parses commas before the pathname matcher. Pass separate glob flags.
JS_INCLUDES = ["**/*.js", "**/*.jsx", "**/*.mjs", "**/*.cjs", "**/*.ts", "**/*.tsx"]
TOOL_FAILURE = {"tools/missing", "ruff/engine-error", "security/jvm-analysis-failed"}


@dataclass(frozen=True)
class Scan:
    report: dict
    status: int
    elapsed_ms: float
    stderr: str


def command(args, *, cwd=None, env=None, capture=False):
    return subprocess.run(
        [str(arg) for arg in args],
        cwd=cwd,
        env=env,
        check=True,
        text=True,
        stdout=subprocess.PIPE if capture else sys.stderr,
        stderr=sys.stderr,
    )


def output(args, *, cwd=None):
    return command(args, cwd=cwd, capture=True).stdout.strip()


def ensure_original(source, work):
    original = work / "original"
    if not original.exists():
        command(["git", "init", "--quiet", original])
    if not (original / "dist/cli.js").is_file() or not (original / "node_modules").is_dir():
        origin = str(source) if source.is_dir() else "https://github.com/scanaislop/aislop.git"
        command(["git", "-C", original, "fetch", "--quiet", "--depth=1", origin, ORIGINAL_COMMIT])
        command(["git", "-C", original, "checkout", "--quiet", "--detach", ORIGINAL_COMMIT])
        command(["pnpm", "install", "--frozen-lockfile", "--ignore-scripts"], cwd=original)
        command(["pnpm", "build"], cwd=original)
    if output(["git", "-C", original, "rev-parse", "HEAD"]) != ORIGINAL_COMMIT:
        raise ValueError(f"{original} is not the pinned Aislop revision")
    if output(["git", "-C", original, "status", "--short", "--untracked-files=no"]):
        raise ValueError(f"{original} has tracked changes")
    return original


def ensure_snapshot(project, work):
    name = project["name"]
    commit = project["commit"]
    repo = work / "sources" / name
    if not repo.is_dir():
        command(["git", "init", "--quiet", repo])
    object_exists = subprocess.run(
        ["git", "-C", str(repo), "cat-file", "-e", f"{commit}^{{commit}}"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    if object_exists.returncode != 0:
        url = f"https://github.com/{project['repo']}.git"
        command(["git", "-C", repo, "fetch", "--quiet", "--depth=1", url, commit])
    actual = output(["git", "-C", repo, "rev-parse", f"{commit}^{{commit}}"])
    if actual != commit:
        raise ValueError(f"{name} repository did not resolve to the pinned commit")
    license_text = output(["git", "-C", repo, "show", f"{commit}:{project['licenseFile']}"])
    if not license_text.strip():
        raise ValueError(f"{name} has no license text at the pinned file path")
    return repo


def archive_target(project, snapshot, target):
    target.mkdir(parents=True)
    archive = subprocess.Popen(
        ["git", "-C", snapshot, "archive", project["commit"]],
        stdout=subprocess.PIPE,
    )
    try:
        with tarfile.open(fileobj=archive.stdout, mode="r|*") as archive_file:
            archive_file.extractall(target, filter="data")
    finally:
        archive.stdout.close()
        if archive.wait() != 0:
            raise RuntimeError(f"git archive failed for {project['name']}")


def source_digest(target):
    digest = hashlib.sha256()
    for folder, directories, files in os.walk(target):
        directories.sort()
        for name in sorted(files + [name for name in directories if (Path(folder) / name).is_symlink()]):
            path = Path(folder) / name
            digest.update(os.fsencode(str(path.relative_to(target))))
            digest.update(b"\0")
            if path.is_symlink():
                digest.update(b"link\0")
                digest.update(os.fsencode(os.readlink(path)))
            else:
                digest.update(b"file\0")
                with path.open("rb") as file:
                    digest.update(hashlib.file_digest(file, "sha256").digest())
    return digest.hexdigest()


def ensure_ruff(work):
    venv = work / f"ruff-{RUFF_VERSION}"
    ruff = venv / ("Scripts/ruff.exe" if os.name == "nt" else "bin/ruff")
    if not ruff.is_file():
        command(["uv", "venv", "--python", sys.executable, venv])
        interpreter = venv / ("Scripts/python.exe" if os.name == "nt" else "bin/python")
        command(["uv", "pip", "install", "--python", interpreter, f"ruff=={RUFF_VERSION}"])
    if output([ruff, "--version"]) != f"ruff {RUFF_VERSION}":
        raise ValueError(f"{ruff} does not match the pinned Ruff version")
    return ruff


def scan_environment(work, original, ruff, threads):
    env = os.environ.copy()
    state = work / "state"
    for subdir in ("cache", "config", "data", "state"):
        directory = state / subdir
        directory.mkdir(parents=True, exist_ok=True)
        env[f"XDG_{subdir.upper()}_HOME"] = str(directory)
    tools = original / "node_modules/.bin"
    tool_paths = [str(ruff.parent)] if ruff else []
    tool_paths.append(str(tools))
    env.update(
        {
            "PATH": os.pathsep.join([*tool_paths, env.get("PATH", "")]),
            "STATIX_TOOL_DIR": str(tools),
            "SLOPDETECTOR_TOOL_DIR": str(tools),
            "STATIX_NO_HISTORY": "1",
            "AISLOP_NO_TELEMETRY": "1",
            "AISLOP_NO_UPDATE_NOTIFIER": "1",
            "AISLOP_NO_HISTORY": "1",
            "NO_COLOR": "1",
            "DO_NOT_TRACK": "1",
            "CI": "true",
            "RUFF_NO_CACHE": "true",
            "RAYON_NUM_THREADS": str(threads),
            "CARGO_NET_OFFLINE": "true",
        }
    )
    return env


def scan(executable, target, project, env, timeout):
    language = project["language"]
    includes = JS_INCLUDES if language in {"JavaScript", "TypeScript"} else [CODE_GLOBS[language]]
    args = [*executable, "scan", str(target), "--json"]
    for pattern in includes:
        args.extend(("--include", pattern))
    start = time.perf_counter_ns()
    process = subprocess.Popen(
        args,
        cwd=target,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        start_new_session=os.name == "posix",
    )
    try:
        stdout, stderr = process.communicate(timeout=timeout)
    except subprocess.TimeoutExpired as exc:
        if os.name == "posix":
            os.killpg(process.pid, signal.SIGKILL)
        else:
            process.kill()
        process.communicate()
        raise RuntimeError(f"Scan exceeded {timeout}s: {shlex.join(args)}") from exc
    elapsed_ms = (time.perf_counter_ns() - start) / 1e6
    stderr = stderr.decode(errors="replace")
    try:
        report = json.loads(stdout)
    except (ValueError, UnicodeDecodeError) as exc:
        raise RuntimeError(
            f"No JSON report from {shlex.join(args)} (exit {process.returncode}): "
            f"{stderr[:1000]}\n{stdout[:1000]!r}"
        ) from exc
    for key in ("coverage", "diagnostics", "score", "scoreable", "summary", "engines"):
        if not isinstance(report, dict) or key not in report:
            raise RuntimeError(f"Missing JSON field {key!r} from {shlex.join(args)}")
    if process.returncode not in (0, 1):
        raise RuntimeError(f"Scan failed with unexpected exit {process.returncode}: {stderr[:1000]}")
    return Scan(report, process.returncode, elapsed_ms, stderr)


def diagnostic_identity(item, target, exact=True):
    file_path = Path(item["filePath"])
    if file_path.is_absolute():
        try:
            file_path = file_path.relative_to(target)
        except ValueError:
            pass
    common = (item["engine"], item["rule"], file_path.as_posix(), item["severity"])
    if not exact:
        return common
    context = {
        key: value
        for key, value in item.items()
        if key not in {"engine", "rule", "filePath", "severity", "line", "column", "message", "fixable"}
    }
    return (
        *common,
        item["line"],
        item["column"],
        item["message"],
        item["fixable"],
        json.dumps(context, ensure_ascii=False, sort_keys=True),
    )


def finding_counts(report, target, exact=True):
    return Counter(diagnostic_identity(item, target, exact) for item in report["diagnostics"])


def engine_outcomes(report):
    return {
        engine: {
            "issues": details.get("issues"),
            "skipped": details.get("skipped", False),
            "failed": details.get("failed", False),
            "missingTools": sorted(details.get("missingTools", [])),
        }
        for engine, details in report["engines"].items()
    }


def timing_eligibility(result, target, profile):
    report = result.report
    engines = engine_outcomes(report)
    missing_engines = PROFILES[profile].difference(engines)
    missing_tools = {tool for details in engines.values() for tool in details["missingTools"]}
    failures = [name for name, details in engines.items() if details["failed"]]
    skipped_engines = [
        name for name, details in engines.items() if details["skipped"] and name in PROFILES[profile]
    ]
    tool_diagnostics = {item["rule"] for item in report["diagnostics"]} & TOOL_FAILURE
    if report["score"] is None or report["scoreable"] is not True:
        return "scan did not produce a score"
    if missing_engines or missing_tools or failures or tool_diagnostics or skipped_engines:
        return (
            f"engines missing={sorted(missing_engines)} failed={sorted(failures)} "
            f"skipped={sorted(skipped_engines)}, tools missing={sorted(missing_tools)} "
            f"failed={sorted(tool_diagnostics)}"
        )
    if not isinstance(report["summary"].get("files"), int) or report["summary"]["files"] <= 0:
        return "scan did not report a positive source file count"
    for item in report["diagnostics"]:
        diagnostic_identity(item, target)
    return None


def stable_report(result, target):
    report = result.report
    summary = {k: v for k, v in report["summary"].items() if k != "elapsed"}
    return {
        "exitCode": result.status,
        "schemaVersion": report.get("schemaVersion"),
        "score": report["score"],
        "label": report.get("label"),
        "scoreable": report["scoreable"],
        "coverage": report["coverage"],
        "summary": summary,
        "engines": engine_outcomes(report),
        "engineDefinitions": report.get("engineDefinitions"),
        "findingAssessment": report.get("findingAssessment"),
        "diagnostics": finding_counts(report, target),
    }


def compare(original, rust, target):
    o = stable_report(original, target)
    r = stable_report(rust, target)
    fields = [key for key in o if key != "diagnostics" and o[key] != r[key]]
    common = o["diagnostics"] & r["diagnostics"]
    upstream_only = o["diagnostics"] - r["diagnostics"]
    rust_only = r["diagnostics"] - o["diagnostics"]
    coarse_overlap = finding_counts(original.report, target, exact=False) & finding_counts(
        rust.report, target, exact=False
    )
    return {
        "exact": not fields and not upstream_only and not rust_only,
        "differingFields": fields,
        "matched": common.total(),
        "sameFileRuleSeverity": coarse_overlap.total(),
        "upstreamOnly": upstream_only.total(),
        "rustOnly": rust_only.total(),
        "upstreamOnlyRules": summarize_rules(upstream_only),
        "rustOnlyRules": summarize_rules(rust_only),
    }


def summarize_rules(counts):
    totals = Counter()
    for (_engine, rule, *_details), count in counts.items():
        totals[rule] += count
    return dict(totals.most_common())


def timing_summary(results, target, profile):
    elapsed = [round(result.elapsed_ms, 3) for result in results]
    # Each invocation gets a fresh process. Drift in scoring/findings means
    # the timings cannot support a claim about a fixed amount of work.
    first = stable_report(results[0], target)
    stable = all(stable_report(result, target) == first for result in results[1:])
    problems = sorted({problem for r in results if (problem := timing_eligibility(r, target, profile))})
    report = results[0].report
    return {
        "medianMs": round(statistics.median(elapsed), 3),
        "minMs": min(elapsed),
        "maxMs": max(elapsed),
        "samplesMs": elapsed,
        "stable": stable,
        "problems": problems,
        "score": report["score"],
        "diagnostics": len(report["diagnostics"]),
        "files": report["summary"]["files"],
        "coverage": report["coverage"],
        "engines": first["engines"],
        "ruleCounts": summarize_rules(first["diagnostics"]),
    }


def save_json(path, value):
    pending = path.with_suffix(".tmp")
    pending.write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    pending.replace(path)


def run_case(project, profile, snapshot, session, executables, env, args, index):
    name = project["name"]
    target = session / "targets" / profile / name
    archive_target(project, snapshot, target)
    config_dir = target / ".aislop"
    config_dir.mkdir(exist_ok=True)
    config = config_dir / "config.yml"
    if any((target / directory / filename).exists()
           for directory in (".aislop", ".statix", ".slopdetector")
           for filename in ("config.yml", "config.yaml", "rules.yml", "rules.yaml")):
        raise RuntimeError(f"{name} snapshot includes scanner configuration")
    shutil.copyfile(HERE / "profiles" / f"{profile}.yml", config)
    original_digest = source_digest(target)
    print(f"Running {name} ({profile})", file=sys.stderr, flush=True)

    seen = {flavor: [] for flavor in executables}
    for turn in range(args.warmups + args.runs):
        flavors = list(executables)
        if (turn + index) % 2:
            flavors.reverse()
        for flavor in flavors:
            result = scan(executables[flavor], target, project, env, args.timeout)
            if turn >= args.warmups:
                seen[flavor].append(result)

    if source_digest(target) != original_digest:
        raise RuntimeError(f"{name} source archive was changed during {profile} measurement")
    case = {"name": name, "profile": profile, "sourceSha256": original_digest}
    for flavor, results in seen.items():
        case[flavor] = timing_summary(results, target, profile)
        save_json(session / f"{profile}-{name}-{flavor}.json", results[0].report)
        warnings = sorted({result.stderr for result in results if result.stderr})
        if warnings:
            (session / f"{profile}-{name}-{flavor}.stderr").write_text("\n".join(warnings))
    if "rust" in seen:
        case["parity"] = compare(seen["original"][0], seen["rust"][0], target)
        if case["parity"]["exact"] and all(
            case[flavor]["stable"] and not case[flavor]["problems"] for flavor in seen
        ):
            case["sameWorkSpeedup"] = round(
                case["original"]["medianMs"] / case["rust"]["medianMs"], 3
            )
    return case


def report_markdown(report):
    machine = report["machine"]
    toolchain = report["toolchain"]
    lines = [
        "# Aislop ve statix tarama karşılaştırması",
        "",
        f"Aislop commit'i `{report['originalCommit'][:12]}`. "
        f"Her uygulama için {report['warmups']} ısınma ve {report['runs']} ölçüm. "
        "Süreler milisaniye cinsinden medyan duvar saati süresidir.",
        f"Ortamdaki mantıksal işlemci sayısı {machine['cpuCount']}. "
        f"Rayon sınırı {machine['rayonThreads']}. Node.js `{toolchain['node']}`.",
        "",
        "| Profil | Proje | Aislop ms | statix ms | Dosya | Puan | Bulgu | Eş davranış hız oranı |",
        "|---|---|---:|---:|---|---|---|---:|",
    ]
    for case in report["cases"]:
        o = case["original"]
        r = case.get("rust", {})
        rust_ms = f"{r['medianMs']:.2f}" if r else "·"
        files = f"{o['files']} / {r.get('files', '·')}"
        score = f"{o['score']} / {r.get('score', '·')}"
        diagnostics = f"{o['diagnostics']} / {r.get('diagnostics', '·')}"
        ratio = case.get("sameWorkSpeedup")
        label = f"{ratio:.2f}×" if ratio else "·"
        lines.append(
            f"| {case['profile']} | {case['name']} | {o['medianMs']:.2f} | "
            f"{rust_ms} | {files} | {score} | {diagnostics} | {label} |"
        )
    notes = []
    for case in report["cases"]:
        name = f"{case['profile']} / {case['name']}"
        parity = case.get("parity")
        if parity and not parity["exact"]:
            fields = ", ".join(parity["differingFields"]) or "bulgular"
            notes.append(
                f"- **{name}** alan farkı {fields}. Tam eşleşen {parity['matched']} bulgu, "
                f"Aislop'a özgü {parity['upstreamOnly']}, Statix’e özgü {parity['rustOnly']} kayıt."
            )
        for flavor, label in (("original", "Aislop"), ("rust", "statix")):
            result = case.get(flavor)
            if result and (not result["stable"] or result["problems"]):
                notes.append(
                    f"- **{name} / {label}** "
                    + ("Tekrarlar farklı sonuç üretti. " if not result["stable"] else "")
                    + " ".join(result["problems"])
                )
    if notes:
        lines.extend(["", "## Sonucu etkileyen farklar", "", *notes])
    return "\n".join(lines) + "\n"


def parse_args():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--original-source", type=Path, default=ROOT.parent / "aislop")
    parser.add_argument("--work-dir", type=Path, default=HERE / ".work")
    parser.add_argument("--rust-bin", type=Path, default=ROOT / "target/release/statix")
    parser.add_argument("--project", action="append", help="Run the named project. Repeat to select more.")
    parser.add_argument("--profile", choices=PROFILES, action="append")
    parser.add_argument("--warmups", type=int, default=2)
    parser.add_argument("--runs", type=int, default=7)
    parser.add_argument("--timeout", type=int, default=120)
    parser.add_argument("--rayon-threads", type=int, default=4)
    parser.add_argument("--prepare-only", action="store_true")
    parser.add_argument("--original-only", action="store_true")
    parser.add_argument("--require-parity", action="store_true", help="Return 1 if any case cannot substantiate a speedup.")
    args = parser.parse_args()
    if args.warmups < 0 or min(args.runs, args.timeout, args.rayon_threads) <= 0:
        parser.error("Expected nonnegative warmups and positive runs, timeout and thread count")
    if args.original_only and args.require_parity:
        parser.error("--require-parity requires both implementations")
    return args


def main():
    args = parse_args()
    profiles = list(dict.fromkeys(args.profile or PROFILES))
    all_projects = json.loads((HERE / "projects.json").read_text())
    if invalid := set(args.project or ()) - {item["name"] for item in all_projects}:
        raise ValueError(f"Unknown benchmark project: {', '.join(sorted(invalid))}")
    projects = [item for item in all_projects if not args.project or item["name"] in args.project]
    work = args.work_dir.resolve()
    work.mkdir(parents=True, exist_ok=True)
    original = ensure_original(args.original_source.resolve(), work)
    with ThreadPoolExecutor(max_workers=PARALLEL_DOWNLOADS) as pool:
        snapshots = dict(zip([p["name"] for p in projects], pool.map(lambda p: ensure_snapshot(p, work), projects)))
    external_python = "extended" in profiles and any(p["language"] == "Python" for p in projects)
    ruff = ensure_ruff(work) if external_python else None
    if args.prepare_only:
        print(f"Prepared pinned toolchain and {len(snapshots)} repositories in {work}")
        return 0

    binary = args.rust_bin.resolve()
    if not args.original_only and not binary.is_file():
        raise RuntimeError(f"Missing statix binary at {binary}. Run cargo build --release first.")
    executables = {"original": [shutil.which("node"), str(original / "dist/cli.js")]}
    if not args.original_only:
        executables["rust"] = [str(binary)]
    session = work / (time.strftime("%Y%m%dT%H%M%SZ", time.gmtime()) + f"-{os.getpid()}")
    session.mkdir()
    env = scan_environment(work, original, ruff, args.rayon_threads)
    tool_bin = original / "node_modules/.bin"
    report = {
        "createdAt": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "originalCommit": ORIGINAL_COMMIT,
        "rustSha256": hashlib.sha256(binary.read_bytes()).hexdigest() if not args.original_only else None,
        "warmups": args.warmups,
        "runs": args.runs,
        "machine": {
            "platform": platform.platform(),
            "cpuCount": len(os.sched_getaffinity(0)) if hasattr(os, "sched_getaffinity") else os.cpu_count(),
            "rayonThreads": args.rayon_threads,
        },
        "toolchain": {
            "node": output(["node", "--version"]),
            "pnpm": output(["pnpm", "--version"], cwd=original),
            "oxlint": output([tool_bin / "oxlint", "--version"]),
            "biome": output([tool_bin / "biome", "--version"]),
            "ruff": output([ruff, "--version"]) if ruff else None,
        },
        "projects": projects,
        "profiles": {p: sorted(PROFILES[p]) for p in profiles},
        "cases": [],
    }
    for profile in profiles:
        for index, project in enumerate(projects):
            if profile == "extended" and not project["extended"]:
                continue
            case = run_case(project, profile, snapshots[project["name"]], session, executables, env, args, index)
            report["cases"].append(case)
            save_json(session / "results.json", report)
    (session / "results.md").write_text(report_markdown(report), encoding="utf-8")
    print(session / "results.md")
    if args.require_parity and any("sameWorkSpeedup" not in case for case in report["cases"]):
        return 1
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (RuntimeError, ValueError, OSError, subprocess.SubprocessError) as error:
        print(error, file=sys.stderr)
        sys.exit(2)
