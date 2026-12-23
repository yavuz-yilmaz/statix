"""Run the local Statix / SonarQube accuracy experiment. See SONAR.md."""

import argparse
import fcntl
import json
import os
import shutil
from contextlib import nullcontext
from pathlib import Path

from sonarbench import dataset, scans, scoring
from sonarbench.local import isolated

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent


def main():
    p = argparse.ArgumentParser(description=__doc__)
    modes = p.add_mutually_exclusive_group()
    modes.add_argument("--prepare-only", action="store_true")
    modes.add_argument("--trial-only", action="store_true")
    modes.add_argument("--report-only", action="store_true")
    p.add_argument(
        "--isolated",
        action="store_true",
        help="Use temporary local Docker containers for the full experiment",
    )
    p.add_argument("--output", type=Path, default=HERE / ".work/quality")
    p.add_argument("--report-dir", type=Path)
    p.add_argument("--pilot", type=Path, default=ROOT.parent / "pilot/perfbench/datasets/pilot-10000")
    p.add_argument("--source", type=Path, default=ROOT.parent / "CodeSearchNet")
    p.add_argument("--node", type=Path, default=Path.home() / ".sonar/js/node-runtime/node")
    p.add_argument("--binary", type=Path, default=ROOT / "target/release/statix")
    p.add_argument("--project", default="statix-qualitybench")
    args = p.parse_args()
    if args.isolated and (args.trial_only or args.prepare_only or args.report_only):
        p.error("--isolated is for a full run only")
    os.umask(0o077)
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    with (out / ".lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        manifest = out / "manifest.json"
        if not args.report_only:
            if not manifest.exists():
                if (out / "sets").exists():
                    raise ValueError("Partial input directory. Select a new --output.")
                node = args.node if args.node.is_file() else shutil.which("node")
                if not node:
                    raise ValueError("Set --node to the Node.js executable")
                dataset.prepare(out, args.pilot, args.source, node)
            cases = json.loads(manifest.read_bytes())["cases"]
            scoring.validate(cases)
            if args.prepare_only:
                print(f"Validated {len(cases)} inputs including the trial")
                return
            if args.isolated and (out / "environment.json").exists():
                p.error("Choose a fresh --output for a new isolated run")
            with isolated(args.project) if args.isolated else nullcontext() as local:
                scans.run(out, args.binary.resolve(), args.project, trial_only=True, local=local)
                trial, *_ = scoring.load(out, trial=True)
                check = scoring.compare(trial, paired=True)
                if check["evaluated"] != 20:
                    raise RuntimeError("Incomplete trial coverage")
                print("Trial coverage verified for 20 pairs")
                if args.trial_only:
                    return
                scans.run(out, args.binary.resolve(), args.project, trial_only=False, local=local)
        from sonarbench.report import write

        rows, runs, env, dataset_info = scoring.load(out)
        results = scoring.summarize(rows)
        dest = args.report_dir or out / "report"
        write(dest, results, rows, runs, env, dataset_info)
        print(json.dumps(results["paired"]["all"], indent=2))
        print(dest.resolve())


if __name__ == "__main__":
    main()
