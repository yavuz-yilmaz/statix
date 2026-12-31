<div align="center">

<img src="docs/assets/statix-banner.svg" alt="Statix — fast, reproducible static analysis" width="100%">

[![CI](https://github.com/yavuz-yilmaz/statix/actions/workflows/ci.yml/badge.svg)](https://github.com/yavuz-yilmaz/statix/actions/workflows/ci.yml)
![Rust 1.88+](https://img.shields.io/badge/Rust-1.88%2B-DEA584?logo=rust&logoColor=white)
![License MIT](https://img.shields.io/badge/license-MIT-34D399)
![Version 0.1.0](https://img.shields.io/badge/version-0.1.0-64748B)

**Catch low-quality code early. Measure it consistently. Fix it safely.**

[Quick start](#quick-start) · [What it detects](#what-it-detects) · [Benchmarks](#benchmarks) · [Integrations](#integrations) · [Turkish documentation](README.tr.md)

</div>

---

## Why Statix?

Code can compile and still be brittle. AI-assisted development makes it particularly easy to accumulate swallowed exceptions, unreachable branches, redundant code, superficial tests and architectural violations.

**Statix** is a Rust-based static analysis toolkit for detecting these quality problems in ordinary and AI-assisted code. It combines native structural and pattern-based checks with optional language-specific tools, reports findings by location and rule, calculates a configurable quality score, and supports deterministic mechanical fixes.

It is **not an AI-authorship classifier**: a finding identifies a code pattern, not who or what wrote it. Native scanning and mechanical fixes do not require an LLM or API key.

| | Component | What it gives you |
|---|---|---|
| ⚡ | Native Rust engine | Parallel file discovery and analysis with Rayon; Oxc AST traversal for JS/TS |
| 🎯 | Actionable diagnostics | Rule IDs, severity, file/line locations, explanations and fixability |
| 📊 | Quality gate | Configurable 0–100 score, coverage, thresholds and baseline management |
| 🛠️ | Safe remediation | Preview mechanical changes, apply supported fixes and roll back failed checks |
| 🔌 | Developer workflows | Git-aware scans, JSON/SARIF, CI, editor integrations, pre-commit and MCP |

## Quick start

**Requirements:** Rust 1.88+ and Git. The native quality checks run without installing a language-specific linter.

```bash
git clone https://github.com/yavuz-yilmaz/statix.git
cd statix
cargo build --locked --release
cargo install --locked --path .
```

Scan any project:

```bash
statix scan .
statix scan . --json
statix scan . --explain-scope --json
statix scan . --changes --base origin/main
statix ci . --sarif
```

### Try the example fixture

The repository includes a small, deliberately flawed mixed-language project and its saved reference report. Run it locally to see the scanner in action:

```bash
statix scan benchmarks/fixtures/golden
statix scan benchmarks/fixtures/golden --json
python3 benchmarks/verify_fixture.py --native target/release/statix
```

The fixture intentionally contains quality violations, so its scan is expected to return a nonzero status. The verification script compares the result with the [saved reference](benchmarks/fixtures/golden-expected.json), ignoring timing and version fields.

<img src="docs/assets/fixture-report.svg" alt="Saved fixture report: 61 out of 100, four supported files and example diagnostics" width="100%">

*Illustration generated from the saved fixture report, not a simulated live terminal session.*

### Configure the scan

```bash
statix init .
statix doctor .
statix rules --search ai-slop/unreachable-code --json

statix fix . --dry-run
statix fix . --safe --check "cargo test"
```

Configuration lives in `.statix/config.yml`; use `.statixignore` to exclude paths and `statix-ignore` for documented per-line suppressions. Use the [core profile](benchmarks/profiles/core.yml) for native analysis only. Optional language tooling is installed with `statix tools` (see [the tooling guide](README.tr.md#kurulum-ve-kullanım)).

### Rules

Run `statix rules` to list the built-in catalogue and project architecture rules. Use `statix rules --search ai-slop/unreachable-code --json` to inspect the matching rule and its scoring impact. Rule severities and project-specific exclusions can be configured rather than silencing findings indiscriminately.

## What it detects

| Engine | Typical findings |
|---|---|
| **Code quality** | Long functions, excessive nesting, high parameter counts, duplicated patterns |
| **AI-slop patterns** | Unreachable code, swallowed exceptions, redundant try/catch, unused imports, always-passing tests |
| **Architecture** | Configured import boundaries and forbidden paths |
| **Security** | Potential hard-coded secrets, risky patterns and configured dependency audits |
| **Formatting & lint** | Biome, Oxlint, Ruff and optional ecosystem-specific checks |

Many checks are native; expanded language coverage depends on the project's configuration and the available external tools. Architecture rules are opt-in. Findings need context and human review; Statix is not a substitute for comprehensive security or correctness testing.

## How it works

<img src="docs/assets/architecture.svg" alt="Architecture: repository scope and Git diff feed native and optional analysis engines, then a scoring and reporting pipeline outputs terminal, JSON, SARIF and CI results." width="100%">

1. **Discover** files, language support, Git changes and project configuration.
2. **Analyze** with the enabled engines, parallelizing native work and retaining stable diagnostics.
3. **Consolidate** rule severity, ignore directives, baselines, coverage and density-aware quality scoring.
4. **Report** results to the terminal, CI, JSON, SARIF or an editor; preview or apply supported mechanical fixes.

For implementation details, see [Architecture](docs/architecture.md).

## Benchmarks

<img src="docs/assets/benchmark.svg" alt="December 24, 2026 benchmark: Statix 196 of 200 pairs and 0.163 seconds median; SonarQube 200 of 200 and 93.390 seconds." width="100%">

The December 24, 2026 comparison evaluates four shared error patterns (Python and JavaScript) across **200 controlled positive/control pairs**, or **400 files**, on the same machine. The timing experiment uses six measured runs after a warm-up.

| Metric | Statix | SonarQube |
|---|---:|---:|
| Correctly separated pairs | 196 / 200 | 200 / 200 |
| Recall (positive files) | 98.50% | 100% |
| Precision | 99.49% | 100% |
| Median analysis time | 0.163 s | 93.390 s |

Results remained unchanged across the six timing runs. Statix also has a separate real-project performance study of two native builds; on Undici's 152-file core scan, the median dropped from about 293 ms to 130 ms with matching findings.

> **Scope matters.** Statix ran its code-quality and AI-slop engines, while SonarQube ran broader quality profiles (425 JS and 409 Python rules), including server-side processing. The numbers describe this experiment, not an overall speed or accuracy comparison between the products.

- [Benchmark method and limitations](benchmarks/SONAR.md)
- [Six-run timings](benchmarks/results/2026-12-24-sonar/paired/timings.csv) · [File-level decisions](benchmarks/results/2026-12-24-sonar/paired/decisions.csv) · [Summary](benchmarks/results/2026-12-24-sonar/paired/summary.json)
- [Native performance study](benchmarks/results/2026-12-15-native.md)
- [12-slide presentation (PDF)](docs/Statix-12.pdf) · [PowerPoint](docs/Statix-12.pptx)

## Integrations

| Workflow | Integration |
|---|---|
| Git | `scan --changes`, `scan --staged`, [pre-commit hook](.pre-commit-hooks.yaml) |
| CI | `statix ci` and [composite GitHub Action](action.yml); quality thresholds and baseline |
| Editors | [VS Code extension](editors/vscode/README.md) and [JavaScript framework adapters](editors/frameworks/) |
| Coding agents | `statix mcp`, optional local-provider repair sessions in Git worktrees, optional editing hooks |
| Reporting | Terminal, JSON and SARIF; per-engine timings and coverage |

Example quality gate (in a checkout of this repository):

```bash
cargo build --locked --release
./target/release/statix ci /path/to/project --sarif
```

Set `ci.failBelow`, `ci.failOnMissingTools` and optional `ci.baseline` in project configuration to match your team's policy. Inspect coverage before relying on a score.

## Repository layout

```text
src/                 Rust CLI, discovery, scoring, engines and remediation
data/                rule catalog and pinned tool metadata
tests/               Rust CLI and workflow integration tests
benchmarks/          reproducible benchmark tools, fixtures and raw results
editors/             VS Code extension and JS framework adapters
docs/                architecture, presentation and visual assets
.github/workflows/   project verification workflow
```

## Development and verification

```bash
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 -m unittest discover -s benchmarks -p 'test_*.py'
```

Benchmark scripts use Python 3.12+ and Node.js for JavaScript parsing. The [validation report](benchmarks/VALIDATION.md) documents prior native, parity, integration and external-tool checks. Benchmark data can be audited without rerunning SonarQube.

## License and acknowledgements

Statix is distributed under the [MIT license](LICENSE). It builds on source code and rule metadata from [Aislop](https://github.com/scanaislop/aislop) by Kenny Olawuwo and contributors; original copyright and license notices are retained. See the [project history](https://github.com/yavuz-yilmaz/statix/commits/main/) and [benchmark methodology](benchmarks/README.md) for the development and evaluation record.

---

<div align="center"><sub>Statix · Static analysis for better engineering workflows</sub></div>
