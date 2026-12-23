import ast
import csv
import json
import os
import shutil
import unittest
from collections import Counter
from io import BytesIO
from pathlib import Path
from unittest.mock import MagicMock, patch
from urllib.parse import parse_qs

from sonarbench import dataset, local, scans, scoring


class LabelTests(unittest.TestCase):
    def test_dead_call_and_new_lines(self):
        source = "def read(x):\n    audit(x)\n    return x\n"
        group = dataset.python_cases(source, False, "blank")["py_dead"]
        control, bad, styled, styled_bad = group["cases"]
        self.assertEqual(control, {"code": source, "span": [2, 2]})
        self.assertEqual(bad["span"], [3, 3])
        self.assertEqual(styled_bad["span"], [4, 4])
        self.assertEqual(ast.dump(ast.parse(bad["code"])), ast.dump(ast.parse(styled_bad["code"])))
        self.assertEqual(styled["span"], [3, 3])
        self.assertEqual(
            dataset.python_cases("def f():\n    return\n    g()\n    return", False, "indent"), {}
        )

    def test_only_shared_python_semantics(self):
        fmt = "def f():\n    try:\n        x()\n    except{}:\n        {}\n"
        for handler, body in [
            (" BaseException", "pass"),
            ("", "raise"),
            (" SystemExit", "pass"),
            (" Exception", "pass"),
            (" ValueError as e", "pass"),
        ]:
            self.assertFalse(dataset.python_cases(fmt.format(handler, body), True, None))
        typed = fmt.format(" ValueError", "pass")
        bare = fmt.format("", "pass")
        self.assertFalse(dataset.python_cases(typed, True, None)["py_except"]["positive"])
        self.assertTrue(dataset.python_cases(bare, True, None)["py_except"]["positive"])
        cases = dataset.python_cases(typed, False, "comment")["py_except"]["cases"]
        self.assertEqual(cases[1], {"code": bare, "span": [4, 4]})
        self.assertEqual(cases[3]["span"], [5, 5])

    def test_javascript_eligibility(self):
        local = Path.home() / ".sonar/js/node-runtime/node"
        node = os.getenv("SONAR_BENCH_NODE") or (local if local.is_file() else shutil.which("node"))
        if not node:
            self.skipTest("Node.js unavailable")

        def check(texts, natural):
            return dataset.analyze(
                [({"sha256": dataset.digest(t.encode())}, t) for t in texts],
                "javascript",
                natural,
                node,
                {},
            )

        catch = "function f(){try { run(); } catch (e) { %s }}"
        valid, different, finally_, normal = check(
            [
                catch % "throw e;",
                catch % "throw other;",
                (catch % "throw e;")[:-1] + "finally {stop();}}",
                catch % "recover(e);",
            ],
            True,
        )
        self.assertTrue(valid["js_catch"]["positive"])
        self.assertFalse(different)
        self.assertFalse(finally_)
        self.assertFalse(normal["js_catch"]["positive"])
        # If the swap would create a new CallExpression through ASI, discard it.
        swapped, unsafe = check(
            ["function f(){\n  log();\n  return x;\n}", "function f(){\n  (log)();\n  return x\n}"], False
        )
        self.assertEqual(swapped["js_dead"]["cases"][1]["span"], [3, 3])
        self.assertNotIn("js_dead", unsafe)

    def test_selection_reproducible_and_capped(self):
        pool = [({"repo": repo, "sha256": repo + str(i), "row": i}, {}) for repo in "abc" for i in range(5)]

        def choose(items, n):
            return dataset.choose(items, n, set(), Counter())

        self.assertEqual(choose(pool, 8), choose(pool[::-1], 8))
        self.assertEqual(len({r[0]["repo"] for r in choose(pool, 3)}), 3)
        with self.assertRaises(ValueError):
            choose(pool, 10)


def row(key, label, statix, sonar):
    return {"id": key, "positive": label, "statix": [statix], "sonar": [sonar]}


class ScoreTests(unittest.TestCase):
    def test_target_matching(self):
        c = {"file": "sample.py", "span": [4, 5], "group": "py_except"}
        hit = ("sample.py", "python:S5754", 5)
        hits = {hit, hit, ("other.py", "python:S5754", 4)}
        self.assertTrue(scoring.decision(c, "sonar", hits, []))
        self.assertIsNone(scoring.decision(c, "sonar", hits, ["sample.py"]))
        self.assertFalse(scoring.decision(c, "statix", hits, []))
        c["span"] = [4, 4]
        self.assertFalse(scoring.decision(c, "sonar", hits, []))

    def test_partial_pair_removed_for_both_tools(self):
        rows = [
            row(1, True, True, None),
            row(1, False, False, False),
            row(2, True, True, False),
            row(2, False, False, False),
        ]
        data = scoring.compare(rows, True)
        self.assertEqual(data["evaluated"], 1)
        self.assertEqual(data["statix"]["n"], 2)
        self.assertEqual(data["sonar"]["covered"], 3)
        self.assertEqual(data["overlap"]["statix_only"], 1)
        self.assertIsNone(data["sonar"]["precision"])
        self.assertEqual(data["sonar"]["f1"], 0)

    def test_first_run_only_and_wrong_control(self):
        rows = [
            row(1, True, True, True),
            row(1, False, True, False),
            row(2, True, False, True),
            row(2, False, False, False),
        ]
        rows[2]["statix"].extend([True, True])
        data = scoring.compare(rows, True)
        self.assertEqual(data["statix"]["correct"], 0)
        self.assertEqual(data["sonar"]["correct"], 2)
        self.assertEqual(data["overlap"]["sonar_only"], 2)
        for key in ["recall", "fpr", "precision", "f1"]:
            self.assertEqual(data["statix"][key], 0.5)
        self.assertEqual(
            scoring.consistency([[True, True, True], [None, True, False], [True, False, True]]),
            {"planned": 3, "evaluated": 2, "changed": 1},
        )

    def test_analyzer_failure(self):
        diagnostic = "ERROR Failed to analyze file [javascript/f.js]: error"
        self.assertEqual(scans.failed_files(diagnostic, {"javascript/f.js"}), {"javascript/f.js"})
        with self.assertRaises(RuntimeError):
            scans.failed_files(diagnostic, {"other.js"})
        with self.assertRaises(RuntimeError):
            scans.failed_files("Some files were automatically excluded because ...", set())
        with self.assertRaises(ValueError):
            scans.statix_findings({"coverage": {"scoreable": False}, "engines": {}}, set(), Path("."))


class LocalSetupTests(unittest.TestCase):
    def test_new_project_and_both_profiles(self):
        http = MagicMock()
        http.open.side_effect = [
            BytesIO(b'{"status":"UP"}'),
            *(BytesIO() for _ in range(4)),
            BytesIO(b'{"token":"local-test"}'),
        ]
        with patch("sonarbench.local.urllib.request.build_opener", return_value=http):
            self.assertEqual(local.initialize("http://127.0.0.1:19000", "example"), "local-test")
        requests = [c.args[0] for c in http.open.call_args_list[1:]]
        values = [parse_qs(req.data.decode()) for req in requests]
        self.assertEqual(values[0]["previousPassword"], ["admin"])
        self.assertNotEqual(values[0]["password"], values[0]["previousPassword"])
        self.assertEqual(values[1]["visibility"], ["private"])
        self.assertEqual([v["language"][0] for v in values[2:4]], ["py", "js"])
        self.assertTrue(all(v["qualityProfile"] == [scans.PROFILE] for v in values[2:4]))


class PublishedResults(unittest.TestCase):
    def test_recompute_summary_from_decisions(self):
        folder = Path(__file__).parent / "results/2026-12-23-sonar"
        archive = json.loads((folder / "summary.json").read_bytes())
        self.assertEqual(len(archive["runs"]), 30)
        with (folder / "cases.csv").open(encoding="utf-8-sig", newline="") as f:
            rows = list(csv.DictReader(f))
        self.assertEqual(len(rows), 900)
        self.assertEqual(len({(c["id"], c["batch"]) for c in rows}), 900)
        for c in rows:
            if c["batch"] == "natural":
                self.assertEqual(c["file_sha256"], c["source_sha256"])
                self.assertEqual(c["split"], "train")
            c["positive"] = bool(int(c["positive"]))
            for t in scans.TOOLS:
                values = [c[f"{t}_{i}"] for i in range(1, 4)]
                c[t] = [bool(int(value)) if value else None for value in values]
        self.assertEqual(scoring.summarize(rows), archive["summary"])


if __name__ == "__main__":
    unittest.main()
