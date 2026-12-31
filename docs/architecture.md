# Architecture

Statix separates project scope, diagnosis, policy, reporting and remediation. The CLI delegates analysis to a Rust library so the same engine pipeline can be used from CI and editor integrations.

| Stage | Major implementation |
|---|---|
| Scope & configuration | `src/config.rs`, `src/discovery.rs`, `src/scan.rs` |
| Native engines | `src/engines/ai_slop/`, `src/engines/code_quality/`; Oxc AST analysis, language-specific checks and Rayon parallelism |
| Optional engines | `src/engines/format.rs`, `src/engines/lint/`, `src/engines/security/`, `src/engines/architecture.rs`; optional tools resolved through trusted paths |
| Policy & reporting | `src/baseline.rs`, `src/scoring.rs`, `src/report.rs`; severity overrides, suppressions, coverage, scoring, JSON and SARIF |
| Remediation | `src/commands/fix/`, `src/commands/agent.rs`; mechanical plans, checks and rollback; optional local-provider repairs in separate Git worktrees |
| Integrations | `src/commands/mcp.rs`, `src/commands/hooks.rs`, `editors/`, `action.yml` |

## Design decisions

- **Native-first:** the core profile measures code quality and common problematic patterns without an AI model call.
- **AST where useful:** JavaScript and TypeScript analysis uses Oxc; fallbacks and checks vary by language. This is a rule-based analyzer, not a provenance or authorship detector.
- **Parallel with reproducible output:** engines and source files can execute in parallel; report parity and stable ordering are tested against fixtures and saved comparisons.
- **Local and configurable:** optional tools, project-level exclusions, severity overrides and baseline scope let teams choose which policies to enforce.
- **Conservative fixes:** preview supported changes first. Verification commands can reject and roll back a mechanical edit. Provider-driven repair runs separately and requires review.
- **Transparent coverage:** unsupported files and failed engines are reported, and a score is withheld when the report is not scoreable. Missing optional tools must be considered when configuring a CI gate (use `ci.failOnMissingTools` for strict tooling coverage).

See [README](../README.md), [benchmark methodology](../benchmarks/README.md) and [validation](../benchmarks/VALIDATION.md).
