import copy
from dataclasses import replace
from pathlib import Path
import unittest

from compare_native import comparable
from run import Scan, compare, timing_eligibility, timing_summary


ROOT = Path("/sample")


def finding(file_path, line=4, message="test"):
    return {
        "filePath": file_path,
        "engine": "ai-slop",
        "rule": "ai-slop/test",
        "severity": "warning",
        "line": line,
        "column": 0,
        "message": message,
        "fixable": False,
    }


def scan_report(diagnostics, elapsed=10):
    return Scan(
        {
            "score": 90,
            "label": "Healthy",
            "scoreable": True,
            "coverage": {"supportedFiles": 2, "unsupportedFiles": 0},
            "summary": {"files": 2, "errors": 0, "warnings": len(diagnostics), "elapsed": f"{elapsed}ms"},
            "engines": {
                "ai-slop": {"skipped": False, "elapsed": elapsed},
                "code-quality": {"skipped": False, "elapsed": elapsed / 2},
            },
            "diagnostics": diagnostics,
        },
        status=0,
        elapsed_ms=elapsed,
        stderr="",
    )


class NativeComparisonTest(unittest.TestCase):
    def test_only_lint_order_and_time_can_vary(self):
        a = dict(finding("a.js"), engine="lint")
        b = dict(finding("b.js"), engine="lint")
        c, d = finding("c.js"), finding("d.js")
        reference = scan_report([a, b, c, d])
        unchanged = copy.deepcopy(reference)
        expected = comparable(reference)
        self.assertEqual(expected, comparable(scan_report([b, a, c, d], elapsed=1)))
        self.assertNotEqual(expected, comparable(scan_report([a, b, d, c])))
        self.assertNotEqual(expected, comparable(scan_report([a, c, b, d])))
        self.assertNotEqual(expected, comparable(scan_report([a, a, c, d])))
        self.assertEqual(unchanged, reference)

    def test_baseline_status_and_errors_are_checked(self):
        result = scan_report([])
        expected = comparable(result)
        self.assertNotEqual(expected, comparable(replace(result, status=1)))
        self.assertNotEqual(expected, comparable(replace(result, stderr="warning")))
        result.report["baseline"] = {"stale": 1}
        self.assertNotEqual(expected, comparable(result))


class ComparisonTest(unittest.TestCase):
    def test_equal_finds_match_across_order_path_and_timing(self):
        upstream = scan_report([finding("a.py"), finding("b.py")])
        rust = scan_report([finding(str(ROOT / "b.py")), finding("a.py")], elapsed=5)
        parity = compare(upstream, rust, ROOT)
        self.assertTrue(parity["exact"])
        self.assertEqual(parity["matched"], 2)

    def test_deduplication_does_not_hide_repeated_findings(self):
        upstream = scan_report([finding("a.py")] * 2)
        rust = scan_report([finding("a.py")])
        parity = compare(upstream, rust, ROOT)
        self.assertFalse(parity["exact"])
        self.assertEqual(parity["matched"], 1)
        self.assertEqual(parity["upstreamOnlyRules"], {"ai-slop/test": 1})

    def test_wrong_position_and_message_are_not_exact_matches(self):
        upstream = scan_report([finding("a.py")])
        rust = scan_report([finding("a.py", line=5, message="other")])
        parity = compare(upstream, rust, ROOT)
        self.assertFalse(parity["exact"])
        self.assertEqual(parity["sameFileRuleSeverity"], 1)
        self.assertEqual(parity["upstreamOnly"], 1)
        self.assertEqual(parity["rustOnly"], 1)

    def test_scoring_or_coverage_mismatch_invalidates_equal_findings(self):
        upstream = scan_report([])
        rust = copy.deepcopy(upstream)
        rust.report["score"] = 95
        rust.report["coverage"]["supportedFiles"] = 1
        parity = compare(upstream, rust, ROOT)
        self.assertFalse(parity["exact"])
        self.assertEqual(parity["differingFields"], ["score", "coverage"])

    def test_run_with_missing_tool_is_ineligible(self):
        failed = scan_report([finding("a.py")])
        failed.report["engines"]["code-quality"]["missingTools"] = ["knip"]
        self.assertIn("knip", timing_eligibility(failed, ROOT, "core"))

    def test_unstable_repeats_are_reported(self):
        result = timing_summary(
            [scan_report([finding("a.py")], elapsed=3), scan_report([], elapsed=5)],
            ROOT,
            "core",
        )
        self.assertEqual(result["medianMs"], 4)
        self.assertFalse(result["stable"])


if __name__ == "__main__":
    unittest.main()
