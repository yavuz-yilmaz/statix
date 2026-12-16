#!/usr/bin/env python3
"""Verify the mixed-language fixture against the saved comparison report."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys


FIXTURES = Path(__file__).resolve().parent / "fixtures"


def normalize(report):
    report["summary"].pop("elapsed")
    for engine in report["engines"].values():
        engine.pop("elapsed")
    for field in ("version", "cliVersion"):
        report.pop(field)
    report["diagnostics"].sort(
        key=lambda d: (d["filePath"], d["line"], d["column"], d["rule"], d["message"])
    )
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--native", type=Path, help="Path to the slopdetector executable")
    parser.add_argument("--upstream", type=Path, help="Path to the built Aislop dist/cli.js")
    parser.add_argument(
        "--print-normalized", action="store_true", help="Print normalized report for inspection"
    )
    args = parser.parse_args()
    if bool(args.native) == bool(args.upstream):
        parser.error("Provide exactly one of --native or --upstream")
    executable = ["node", str(args.upstream.resolve())] if args.upstream else [str(args.native.resolve())]
    target = FIXTURES / "golden"
    result = subprocess.run(
        [*executable, "scan", str(target), "--json"],
        cwd=target,
        env=dict(
            os.environ,
            SLOPDETECTOR_NO_HISTORY="1",
            AISLOP_NO_TELEMETRY="1",
            AISLOP_NO_UPDATE_NOTIFIER="1",
            AISLOP_NO_HISTORY="1",
            NO_COLOR="1",
            CI="true",
        ),
        text=True,
        capture_output=True,
        timeout=30,
    )
    if result.returncode not in (0, 1):
        print(result.stderr, file=sys.stderr)
        return 2
    try:
        actual = normalize(json.loads(result.stdout))
    except (ValueError, KeyError) as error:
        print(f"Invalid report: {error}\n{result.stderr}", file=sys.stderr)
        return 2
    if args.print_normalized:
        print(json.dumps({"exitCode": result.returncode, "report": actual}, indent=2, ensure_ascii=False))
        return 0
    expected = json.loads((FIXTURES / "golden-expected.json").read_text())
    differences = [
        key
        for key in expected["report"].keys() | actual.keys()
        if expected["report"].get(key) != actual.get(key)
    ]
    if result.returncode != expected["exitCode"]:
        differences.append("exitCode")
    if differences:
        print(
            "Fixture differs from the saved report for: " + ", ".join(sorted(differences)),
            file=sys.stderr,
        )
        return 1
    print(f"Fixture matches the saved report: score {actual['score']}, {len(actual['diagnostics'])} findings")
    return 0


if __name__ == "__main__":
    sys.exit(main())
