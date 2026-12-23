"""Produce immutable, tool-independent labels for the Statix/SonarQube experiment."""

import ast
import hashlib
import itertools
import json
import subprocess
import warnings
from collections import Counter, defaultdict
from pathlib import Path

HERE = Path(__file__).resolve().parent
RULES = {
    "py_dead": ("ai-slop/unreachable-code", "python:S1763"),
    "js_dead": ("ai-slop/unreachable-code", "javascript:S1763"),
    "py_except": ("ai-slop/python-bare-except", "python:S5754"),
    "js_catch": ("ai-slop/redundant-try-catch", "javascript:S2737"),
}
BATCHES = ("a", "b", "a_fmt", "b_fmt", "natural")
FORMATS = ("blank", "comment", "indent")
SPECIFIC = {
    "ValueError",
    "KeyError",
    "TypeError",
    "AttributeError",
    "IndexError",
    "OSError",
    "IOError",
    "RuntimeError",
    "ImportError",
    "StopIteration",
    "ZeroDivisionError",
    "NameError",
    "UnicodeError",
    "FileNotFoundError",
}


def digest(data):
    return hashlib.sha256(data).hexdigest()


def rank(key):
    return digest(f"42:{key}".encode())


def save(path, obj):
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(obj, ensure_ascii=False, sort_keys=True, indent=2) + "\n")
    tmp.replace(path)


def parse(code):
    tree = ast.parse(code)
    compile(tree, "<sample>", "exec", dont_inherit=True)
    if len(tree.body) == 1 and isinstance(tree.body[0], (ast.FunctionDef, ast.AsyncFunctionDef)):
        return tree.body[0]
    return None


def handler(fn):
    blocks = [n for n in ast.walk(fn) if isinstance(n, (ast.Try, ast.TryStar))]
    if len(blocks) != 1 or not isinstance(blocks[0], ast.Try) or len(blocks[0].handlers) != 1:
        return None
    h = blocks[0].handlers[0]
    if h.name or any(isinstance(n, ast.Raise) for n in ast.walk(h)):
        return None
    if h.type is None or isinstance(h.type, ast.Name) and h.type.id in SPECIFIC:
        return h
    return None


def target(fn, group, positive):
    if group == "py_except":
        h = handler(fn)
        return h if h and (h.type is None) == positive else None
    if len(fn.body) < 2 or not all(
        isinstance(x, (ast.Assign, ast.AnnAssign, ast.AugAssign, ast.Expr)) for x in fn.body[:-2]
    ):
        return None
    call, ret = fn.body[-2:]
    if positive:
        ret, call = call, ret
    if isinstance(ret, ast.Return) and isinstance(call, ast.Expr) and isinstance(call.value, ast.Call):
        return call
    return None


def variant(code, group, positive, fmt=None):
    fn = parse(code)
    node = target(fn, group, positive) if fn else None
    if not node:
        return None
    if fmt:
        lines = code.split("\n")
        if fmt == "indent":
            for i in range(fn.body[0].lineno - 1, fn.end_lineno):
                if lines[i].strip():
                    lines[i] = "  " + lines[i]
        else:
            lines.insert(node.lineno - 1, "" if fmt == "blank" else " " * node.col_offset + "# processing")
        changed = "\n".join(lines)
        after = parse(changed)
        if not after or ast.dump(fn) != ast.dump(after):
            return None
        return variant(changed, group, positive)
    end = node.lineno if group == "py_except" else node.end_lineno
    return {"code": code, "span": [node.lineno, end]}


def python_cases(code, natural, fmt):
    fn = parse(code)
    if not fn:
        return {}
    if natural:
        h = handler(fn)
        if h:
            positive = h.type is None
            return {"py_except": {"positive": positive, "original": variant(code, "py_except", positive)}}
        return {}
    result = {}
    for group in ("py_dead", "py_except"):
        node = target(fn, group, False)
        if not node:
            continue
        lines = code.split("\n")
        if group == "py_dead":
            ret = fn.body[-1]
            if node.end_lineno >= ret.lineno:
                continue
            lines[node.lineno - 1 : ret.end_lineno] = (
                lines[ret.lineno - 1 : ret.end_lineno]
                + lines[node.end_lineno : ret.lineno - 1]
                + lines[node.lineno - 1 : node.end_lineno]
            )
            changed = "\n".join(lines)
            check = parse(changed)
            if not check:
                continue
            check.body[-2:] = reversed(check.body[-2:])
            if ast.dump(check) != ast.dump(fn):
                continue
        else:
            prefix = "except " + node.type.id + ":"
            line = lines[node.lineno - 1]
            if not line.lstrip().startswith(prefix):
                continue
            lines[node.lineno - 1] = line.replace(prefix, "except:", 1)
            changed = "\n".join(lines)
        cases = [
            variant(source, group, label, style)
            for style in (None, fmt)
            for label, source in enumerate((code, changed))
        ]
        if all(cases):
            result[group] = {"cases": cases, "format": fmt}
    return result


def analyze(rows, lang, natural, node, versions):
    items = [
        {"code": code, "natural": natural, "format": FORMATS[int(rank(meta["sha256"]), 16) % 3]}
        for meta, code in rows
    ]
    if lang == "javascript":
        proc = subprocess.run(
            [node, "--expose-internals", HERE / "javascript.cjs"],
            check=False,
            input=json.dumps(items),
            capture_output=True,
            text=True,
        )
        if proc.returncode:
            raise RuntimeError(proc.stderr[-1200:])
        data = json.loads(proc.stdout)
        results = data.pop("results")
        versions.update(data)
        return results
    results = []
    with warnings.catch_warnings():
        warnings.simplefilter("ignore", SyntaxWarning)
        for item in items:
            try:
                results.append(python_cases(item["code"], natural, item["format"]))
            except (SyntaxError, ValueError, RecursionError):
                results.append({})
    return results


def train(source, lang, excluded, versions):
    import duckdb

    versions["duckdb"] = duckdb.__version__
    file = source / lang / "train-00000-of-00001.parquet"
    with file.open("rb") as stream:
        actual = hashlib.file_digest(stream, "sha256").hexdigest()
    sums = dict(reversed(line.split()) for line in (source / "SHA256SUMS").read_text().splitlines())
    if actual != sums[file.relative_to(source).as_posix()]:
        raise ValueError(f"Unexpected dataset: {file}")
    versions[lang + "_train_sha256"] = actual
    # Python has thousands of positives. Keep a deterministic bounded candidate pool.
    limit = " ORDER BY sha256('42:' || file_row_number) LIMIT 3000" if lang == "python" else ""
    with duckdb.connect(config={"threads": 2}) as db:
        rows = db.execute(
            """
            SELECT repository_name, func_path_in_repository, func_name, func_code_url,
                   file_row_number, func_code_string
            FROM read_parquet(?, file_row_number=true)
            WHERE contains(func_code_string, ?) AND repository_name NOT IN (SELECT unnest(?))
            """
            + limit,
            [str(file), "except" if lang == "python" else "catch", sorted(excluded)],
        )
        while batch := rows.fetchmany(512):
            for repo, path, name, url, number, code in batch:
                yield (
                    {
                        "repo": repo,
                        "path": path,
                        "function": name,
                        "url": url,
                        "row": number,
                        "split": "train",
                        "language": lang,
                        "sha256": digest(code.encode()),
                    },
                    code,
                )


def choose(pool, count, used, repos):
    """Round-robin through repositories, with a strict combined cap of three."""
    chosen = []
    ordered = sorted(pool, key=lambda pair: (rank(pair[0]["sha256"]), pair[0]["row"]))
    for cap in (1, 2, 3):
        for meta, example in ordered:
            if repos[meta["repo"]] >= cap or meta["sha256"] in used:
                continue
            chosen.append((meta, example))
            repos[meta["repo"]] += 1
            used.add(meta["sha256"])
            if len(chosen) == count:
                return chosen
    raise ValueError(f"Only {len(chosen)}/{count} independent examples available")


def prepare(out, pilot, source, node):
    manifest = (pilot / "manifest.jsonl").read_bytes()
    stats = json.loads((pilot / "stats.json").read_bytes())
    if digest(manifest) != stats["manifest_sha256"]:
        raise ValueError("Pilot manifest mismatch")
    original = [json.loads(line) for line in manifest.splitlines()]
    if Counter(x["language"] for x in original) != {"javascript": 5000, "python": 5000}:
        raise ValueError("Expected the 10,000-file pilot")
    versions = {"pilot_sha256": digest(manifest), "source": stats["source"], "seed": 42}
    pilot_repos = {s["repo"] for s in original}
    pilot_hashes = {s["sha256"] for s in original}
    pools = defaultdict(list)

    def read(lang):
        for meta in original:
            if meta["language"] == lang:
                raw = (pilot / "sources" / meta["file"]).read_bytes()
                if digest(raw) != meta["sha256"]:
                    raise ValueError(meta["file"])
                yield meta, raw.decode()

    for natural in (False, True):
        for lang in ("python", "javascript"):
            stream = train(source, lang, pilot_repos, versions) if natural else read(lang)
            for batch in itertools.batched(stream, 250):
                results = analyze(batch, lang, natural, node, versions)
                for (meta, code), result in zip(batch, results, strict=True):
                    if (
                        natural
                        and digest(code.replace("\r\n", "\n").replace("\r", "\n").encode()) in pilot_hashes
                    ):
                        continue
                    for group, example in result.items():
                        pools[group, example.get("positive")].append((meta, example))
            print(
                "Candidates",
                "train" if natural else "pilot",
                lang,
                {str(k): len(v) for k, v in pools.items()},
                flush=True,
            )

    cases = []
    used = set()

    def add(batch, meta, group, label, item, fmt=None):
        extension = "py" if group.startswith("py") else "js"
        key = rank(group + meta["sha256"])[:16]
        file = f"{meta['language']}/f_{key}.{extension}"
        path = out / "sets" / batch / file
        path.parent.mkdir(parents=True, exist_ok=True)
        if path.exists():
            raise ValueError("Duplicate path")
        raw = item["code"].encode()
        path.write_bytes(raw)
        cases.append(
            {
                "batch": batch,
                "id": key,
                "group": group,
                "file": file,
                "source": meta,
                "positive": label,
                "sha256": digest(raw),
                "span": item["span"],
                "format": fmt,
            }
        )

    for group in RULES:
        picked = choose(pools[group, None], 55, used, Counter())
        # Reserve 5 per family for a separate two-arm smoke test.
        order = sorted(picked[:50], key=lambda pair: rank("arm:" + pair[0]["sha256"]))
        for i, (meta, ex) in enumerate(order + picked[50:]):
            for arm in range(2):
                label = (i + arm) % 2
                batch = ("a", "b")[arm]
                if i >= 50:
                    add("trial_" + batch, meta, group, bool(label), ex["cases"][label])
                else:
                    add(batch, meta, group, bool(label), ex["cases"][label])
                    add(batch + "_fmt", meta, group, bool(label), ex["cases"][label + 2], ex["format"])
    for group in ("py_except", "js_catch"):
        repos = Counter()
        for label in (True, False):
            for meta, ex in choose(pools[group, label], 25, used, repos):
                add("natural", meta, group, label, ex["original"])
    save(out / "manifest.json", {"dataset": versions, "cases": cases})
    print("Prepared", Counter(c["batch"] for c in cases), flush=True)
