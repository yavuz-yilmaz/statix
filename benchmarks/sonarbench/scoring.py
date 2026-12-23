"""Evaluate one pre-labelled region per file. Missing files have no prediction."""

import json
from collections import Counter, defaultdict

from .dataset import BATCHES, FORMATS, RULES, digest
from .scans import TOOLS, TRIAL


def validate(cases):
    expected = Counter()
    for group in RULES:
        for batch in ("a", "b", "a_fmt", "b_fmt"):
            for positive in (True, False):
                expected[batch, group, positive] = 25
        for arm, batch in enumerate(TRIAL):
            for i in range(5):
                expected[batch, group, bool((i + arm) % 2)] += 1
        if group in ("py_except", "js_catch"):
            for positive in (True, False):
                expected["natural", group, positive] = 25
    counts = Counter((c["batch"], c["group"], c["positive"]) for c in cases)
    if counts != expected or len({(c["batch"], c["file"]) for c in cases}) != len(cases):
        raise ValueError("Unbalanced or duplicate inputs")
    by_id = defaultdict(dict)
    for c in cases:
        by_id[c["id"]][c["batch"]] = c
        lo, hi = c["span"]
        if not 1 <= lo <= hi:
            raise ValueError("Invalid target region")
    if len(by_id) != 320 or len({c["source"]["sha256"] for c in cases}) != 320:
        raise ValueError("Duplicate source function")
    for arms in by_id.values():
        if "natural" in arms:
            sample = arms["natural"]
            if (
                len(arms) != 1
                or sample["source"]["split"] != "train"
                or sample["sha256"] != sample["source"]["sha256"]
            ):
                raise ValueError("Modified natural sample")
            continue
        left, right = TRIAL if "trial_a" in arms else ("a", "b")
        if (
            arms[left]["positive"] == arms[right]["positive"]
            or len({c["source"]["sha256"] for c in arms.values()}) != 1
            or len({c["group"] for c in arms.values()}) != 1
        ):
            raise ValueError("Invalid pair")
        if left == "a":
            for arm in (left, right):
                base, fmt = arms[arm], arms[arm + "_fmt"]
                if base["positive"] != fmt["positive"] or base["sha256"] == fmt["sha256"]:
                    raise ValueError("Invalid format variant")


def decision(case, tool, hits, skipped):
    if case["file"] in skipped:
        return None
    rule = RULES[case["group"]][TOOLS.index(tool)]
    lo, hi = case["span"]
    return any((case["file"], rule, line) in hits for line in range(lo, hi + 1))


def load(out, trial=False):
    meta = json.loads((out / "environment.json").read_bytes())
    data = (out / "manifest.json").read_bytes()
    if digest(data) != meta["manifest_sha256"]:
        raise ValueError("Manifest changed")
    manifest = json.loads(data)
    validate(manifest["cases"])
    batches = TRIAL if trial else BATCHES
    rows = [dict(c, statix=[], sonar=[]) for c in manifest["cases"] if c["batch"] in batches]
    runs = []
    for batch in batches:
        group = [r for r in rows if r["batch"] == batch]
        files = {c["file"] for c in group}
        for number in range(1, 2 if trial else 4):
            for tool in TOOLS:
                path = out / "raw" / f"{batch}-{number}-{tool}" / "row.json"
                result = json.loads(path.read_bytes())
                if (result["tool"], result["repeat"], result["batch"], result["files"]) != (
                    tool,
                    number,
                    batch,
                    len(files),
                ):
                    raise ValueError(f"Mismatched run: {path}")
                skips = set(result["skipped"])
                findings = result.pop("findings")
                hits = {(f["file"], f["rule"], f["line"]) for f in findings}
                if (skips | {f[0] for f in hits}) - files:
                    raise ValueError("Unexpected file")
                for case in group:
                    case[tool].append(decision(case, tool, hits, skips))
                runs.append(dict(result, findings=len(findings)))
    analyses = [r["analysis"] for r in runs if r["tool"] == "sonar"]
    if not all(analyses) or len(set(analyses)) != len(analyses):
        raise ValueError("Missing or duplicated analysis")
    return rows, runs, meta, manifest["dataset"]


def metrics(cases, tool):
    counts = Counter((c["positive"], c[tool][0]) for c in cases)
    tp, tn, fp, fn = (counts[k] for k in ((True, True), (False, False), (False, True), (True, False)))

    def fraction(n, d):
        return n / d if d else None

    return {
        "tp": tp,
        "tn": tn,
        "fp": fp,
        "fn": fn,
        "n": tp + tn + fp + fn,
        "precision": fraction(tp, tp + fp),
        "recall": fraction(tp, tp + fn),
        "f1": fraction(2 * tp, 2 * tp + fp + fn),
        "fpr": fraction(fp, fp + tn),
    }


def compare(rows, paired):
    by_id = defaultdict(list)
    for r in rows:
        by_id[r["id"]].append(r)
    if any(len(pair) != (2 if paired else 1) for pair in by_id.values()):
        raise ValueError("Invalid number of variants")
    # Both arms and both tools are required for every primary comparison.
    valid = [pair for pair in by_id.values() if all(c[t][0] is not None for c in pair for t in TOOLS)]
    common = [c for pair in valid for c in pair]
    result = {"planned": len(by_id), "evaluated": len(valid)}
    success = {}
    for t in TOOLS:
        success[t] = {pair[0]["id"] for pair in valid if all(c[t][0] == c["positive"] for c in pair)}
        result[t] = dict(
            metrics(common, t), correct=len(success[t]), covered=sum(c[t][0] is not None for c in rows)
        )
    a, b = success.values()
    result["overlap"] = {
        "both": len(a & b),
        "statix_only": len(a - b),
        "sonar_only": len(b - a),
        "neither": len(valid) - len(a | b),
    }
    return result


def consistency(decisions):
    complete = [v for v in decisions if None not in v]
    return {
        "planned": len(decisions),
        "evaluated": len(complete),
        "changed": sum(len(set(v)) > 1 for v in complete),
    }


def summarize(rows):
    summary = {}
    for name, batches in [
        ("paired", ("a", "b")),
        ("formatted", ("a_fmt", "b_fmt")),
        ("natural", ("natural",)),
    ]:
        data = [r for r in rows if r["batch"] in batches]
        groups = ["all"] + [g for g in RULES if any(c["group"] == g for c in data)]
        summary[name] = {
            g: compare([r for r in data if g == "all" or r["group"] == g], name != "natural")
            for g in groups
        }
    lookup = {(r["batch"], r["id"]): r for r in rows}
    formatted = [r for r in rows if r["format"]]
    summary["format_changes"] = {}
    summary["repeat_changes"] = {}
    for t in TOOLS:
        summary["repeat_changes"][t] = consistency([r[t] for r in rows])
        changes = {}
        for group in ("all", *RULES, *FORMATS):
            pairs = [
                (lookup[r["batch"][:-4], r["id"]][t][0], r[t][0])
                for r in formatted
                if group in ("all", r["group"], r["format"])
            ]
            changes[group] = dict(
                consistency(pairs), lost=pairs.count((True, False)), gained=pairs.count((False, True))
            )
        summary["format_changes"][t] = changes
    return summary
