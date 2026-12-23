"""Local full scans, with a fresh source directory per run as in the performance pilot."""

import json
import os
import re
import shutil
import subprocess
import tempfile
import time
import urllib.parse
import urllib.request
from pathlib import Path

from .dataset import BATCHES, HERE, RULES, digest, save

PROFILE = "Sonar way comprehensive"
CORE = HERE.parent / "profiles/core.yml"
TOOLS = ("statix", "sonar")
TRIAL = ("trial_a", "trial_b")


class Sonar:
    def __init__(self, project, local=None):
        self.project = project
        self.host = (
            local[0] if local else os.environ.get("SONAR_HOST_URL", "http://127.0.0.1:9000").rstrip("/")
        )
        if not re.fullmatch(r"http://127\.0\.0\.1:\d+", self.host):
            raise ValueError("Expected a local SonarQube server on 127.0.0.1")
        self.token = local[1] if local else os.environ["SONAR_TOKEN"]
        self.reader = self.token if local else os.getenv("SONAR_READ_TOKEN") or self.token

    def get(self, api, **params):
        url = self.host + "/api/" + api + "?" + urllib.parse.urlencode(params)
        request = urllib.request.Request(url, headers={"Authorization": "Bearer " + self.reader})
        with urllib.request.urlopen(request, timeout=30) as response:
            return json.load(response)

    def pages(self, api, field, **params):
        items = []
        total = None
        while total is None or len(items) < total:
            data = self.get(api, p=len(items) // 500 + 1, ps=500, **params)
            count = data["paging"]["total"]
            if count > 10000 or total is not None and total != count:
                raise ValueError("Unexpected API result count")
            total = count
            if len(data[field]) != min(500, total - len(items)):
                raise ValueError("Incomplete API response")
            items.extend(data[field])
        if len({row["key"] for row in items}) != total:
            raise ValueError("Duplicate API response")
        return items

    def profiles(self):
        profiles = {}
        for profile in self.get("qualityprofiles/search", project=self.project)["profiles"]:
            lang = profile["language"]
            if lang in ("py", "js") and profile["name"] == PROFILE:
                rules = self.pages("rules/search", "rules", qprofile=profile["key"], activation="true")
                active = {r["key"] for r in rules}
                required = {r[1] for g, r in RULES.items() if g.startswith(lang + "_")}
                if not required <= active:
                    raise ValueError(f"Inactive rules: {required - active}")
                profiles[lang] = {
                    "name": PROFILE,
                    "count": len(active),
                    "targets": sorted(required),
                    "sha256": digest(json.dumps(sorted(active)).encode()),
                    "updated": profile["rulesUpdatedAt"],
                }
        if set(profiles) != {"py", "js"}:
            raise ValueError(f"Assign {PROFILE} for Python and JavaScript")
        return profiles

    def idle(self):
        data = self.get("ce/component", component=self.project)
        if data.get("queue") or (data.get("current") or {}).get("status") in ("PENDING", "IN_PROGRESS"):
            raise RuntimeError("Project is busy")

    def wait(self, work):
        report = dict(
            line.split("=", 1)
            for line in (work / "report-task.txt").read_text().splitlines()
            if "=" in line
        )
        for _ in range(600):
            task = self.get("ce/task", id=report["ceTaskId"])["task"]
            if task["componentKey"] != self.project or task["id"] != report["ceTaskId"]:
                raise ValueError("Unexpected analysis")
            if task["status"] == "SUCCESS":
                return task["analysisId"]
            if task["status"] not in ("PENDING", "IN_PROGRESS"):
                raise RuntimeError(task["status"])
            time.sleep(0.5)
        raise TimeoutError("SonarQube processing timeout")

    def collect(self, analysis, expected, log):
        files = self.pages(
            "components/tree", "components", component=self.project, qualifiers="FIL", strategy="leaves"
        )
        index = {f["key"]: f["path"] for f in files}
        if len(index) != len(set(index.values())) or set(index.values()) - expected:
            raise ValueError("Unexpected project files")
        skipped = expected - set(index.values())
        skipped.update(failed_files(log, expected))
        issues = self.pages("issues/search", "issues", components=self.project, resolved="false")
        self.idle()
        latest = self.get("project_analyses/search", project=self.project, ps=1)["analyses"][0]
        if latest["key"] != analysis:
            raise ValueError("A different analysis is visible")
        return [
            {"file": index[d["component"]], "rule": d["rule"], "line": d.get("line") or 0}
            for d in issues
            if d["component"] in index
        ], skipped


def failed_files(log, expected):
    failed = set()
    for line in log.splitlines():
        if "automatically excluded because" in line:
            raise RuntimeError("Unidentified generated files")
        if re.search(
            r"failed to analyze file|unable to parse|cannot parse|failed to parse|error parsing",
            line,
            re.IGNORECASE,
        ):
            matches = {f for f in expected if f in line}
            if not matches:
                raise RuntimeError("Unidentified file error")
            failed.update(matches)
    if not failed and re.search(r"\bERROR\b", log):
        raise RuntimeError("SonarScanner error, see log")
    return failed


def statix_findings(data, expected, src):
    coverage = data["coverage"]
    engines = data["engines"]
    if (
        not coverage["scoreable"]
        or coverage.get("failedEngines")
        or coverage["supportedFiles"] != len(expected)
        or any(e.get("failed") or e.get("missingTools") for e in engines.values())
        or {k for k, v in engines.items() if not v["skipped"]} != {"code-quality", "ai-slop"}
    ):
        raise ValueError("Incomplete Statix scan")
    rows = []
    for item in data["diagnostics"]:
        path = Path(item["filePath"])
        name = (path.relative_to(src) if path.is_absolute() else path).as_posix()
        if name not in expected:
            raise ValueError(name)
        rows.append({"file": name, "rule": item["rule"], "line": item["line"]})
    return rows


def scan(out, batch, number, tool, cases, binary, sonar):
    raw = out / "raw" / f"{batch}-{number}-{tool}"
    raw.mkdir(parents=True, exist_ok=True)
    expected = {c["file"]: c["sha256"] for c in cases if c["batch"] == batch}
    env = {k: v for k, v in os.environ.items() if not k.startswith("SONAR_")}
    with tempfile.TemporaryDirectory(prefix="statix-qb-") as tmp:
        src = Path(tmp) / "sources"
        shutil.copytree(out / "sets" / batch, src)

        def check():
            actual = {
                p.relative_to(src).as_posix(): digest(p.read_bytes())
                for lang in ("javascript", "python")
                for p in (src / lang).rglob("*")
                if p.is_file()
            }
            if not actual or actual != expected:
                raise ValueError("Changed source files")

        check()
        if tool == "sonar":
            sonar.idle()
            work = Path(tmp) / "scanner"
            env.update(SONAR_HOST_URL=sonar.host, SONAR_TOKEN=sonar.token)
            cmd = [
                "sonar-scanner",
                "-Dsonar.projectKey=" + sonar.project,
                "-Dsonar.sources=python,javascript",
                "-Dsonar.sourceEncoding=UTF-8",
                "-Dsonar.javascript.detectBundles=false",
                "-Dsonar.scm.disabled=true",
                f"-Dsonar.working.directory={work}",
            ]
        else:
            (src / ".statix").mkdir()
            shutil.copyfile(CORE, src / ".statix/config.yml")
            cmd = [str(binary), "scan", "--json"]
        start = time.monotonic()
        proc = subprocess.run(
            cmd, check=False, cwd=src, env=env, capture_output=True, text=True, timeout=600
        )
        log = (proc.stdout if tool == "sonar" else "") + "\n" + proc.stderr
        (raw / "scan.log").write_text(log.replace(sonar.token, "***"))
        analysis = None
        if tool == "sonar":
            proc.check_returncode()
            analysis = sonar.wait(work)
            seconds = time.monotonic() - start
            findings, skipped = sonar.collect(analysis, set(expected), log)
        else:
            seconds = time.monotonic() - start
            if proc.returncode not in (0, 1):
                proc.check_returncode()
            data = json.loads(proc.stdout)
            save(raw / "statix.json", data)
            findings, skipped = statix_findings(data, expected, src), set()
        check()
        row = {
            "batch": batch,
            "repeat": number,
            "tool": tool,
            "seconds": seconds,
            "analysis": analysis,
            "skipped": sorted(skipped),
            "findings": findings,
            "files": len(expected),
        }
        save(raw / "row.json", row)
        print(
            f"{batch} #{number} {tool}: {len(findings)} findings, {len(skipped)} skipped, {seconds:.2f}s",
            flush=True,
        )


def run(out, binary, project, trial_only, local=None):
    manifest = out / "manifest.json"
    cases = json.loads(manifest.read_bytes())["cases"]
    sonar = Sonar(project, local)
    status = sonar.get("system/status")
    info = {
        "project": project,
        "server": status["version"],
        "profiles": sonar.profiles(),
        "statix": subprocess.check_output([binary, "--version"], text=True).strip(),
        "statix_sha256": digest(binary.read_bytes()),
        "profile_sha256": digest(CORE.read_bytes()),
        "manifest_sha256": digest(manifest.read_bytes()),
        "scanner": Path(shutil.which("sonar-scanner")).resolve().parent.parent.name,
    }
    path = out / "environment.json"
    if path.exists() and json.loads(path.read_bytes()) != info:
        raise ValueError("Inputs or environment changed, use a separate output directory")
    if not path.exists():
        if sonar.get("project_analyses/search", project=project, ps=1)["analyses"]:
            raise ValueError("Select a dedicated empty project")
        save(path, info)
    schedule = [(b, 1) for b in TRIAL]
    if not trial_only:
        schedule.extend((b, n) for n in range(1, 4) for b in BATCHES)
    for i, (batch, number) in enumerate(schedule):
        for tool in reversed(TOOLS) if i % 2 else TOOLS:
            if not (out / "raw" / f"{batch}-{number}-{tool}/row.json").exists():
                scan(out, batch, number, tool, cases, binary, sonar)
    if sonar.profiles() != info["profiles"]:
        raise ValueError("SonarQube profiles changed during experiment")
