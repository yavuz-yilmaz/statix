use std::collections::{BTreeMap, HashMap};
use std::io::{self, Write};

use anyhow::Result;
use serde::Serialize;
use serde_json::{Value, json};

use crate::baseline;
use crate::discovery::Coverage;
use crate::model::{Diagnostic, EngineName, EngineResult, Severity};
use crate::scoring::{self, CATALOGUE, Score};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub struct Report {
    pub coverage: Coverage,
    pub score: Score,
    pub results: Vec<EngineResult>,
    pub elapsed_ms: f64,
    pub baseline: Option<baseline::Summary>,
}

impl Report {
    pub fn diagnostics(&self) -> impl Iterator<Item = &Diagnostic> {
        self.results.iter().flat_map(|engine| &engine.diagnostics)
    }

    pub fn score(&self) -> Option<i32> {
        self.coverage.scoreable.then_some(self.score.score)
    }

    pub fn json(&self) -> Value {
        json!(self)
    }

    fn engine_summary(&self) -> serde_json::Map<String, Value> {
        let mut engines = serde_json::Map::new();
        for result in &self.results {
            let mut item = json!({
                "issues": result.diagnostics.len(),
                "skipped": result.skipped,
                "elapsed": result.elapsed,
            });
            if result.failed {
                item["failed"] = json!(true);
            }
            if let Some(reason) = result
                .skip_reason
                .as_ref()
                .filter(|_| result.skipped || result.failed)
            {
                item["skipReason"] = json!(reason);
            }
            if !result.missing_tools.is_empty() {
                item["missingTools"] = json!(result.missing_tools);
            }
            engines.insert(result.engine.to_string(), item);
        }
        engines
    }

    pub fn sarif(&self) -> Value {
        let mut descriptors = Vec::new();
        let mut known = HashMap::new();
        let results = self.diagnostics().map(|finding| {
            let index = *known.entry(finding.rule.as_str()).or_insert_with(|| {
                let index = descriptors.len();
                descriptors.push(json!({
                    "id": finding.rule, "name": finding.rule,
                    "shortDescription": {"text": finding.message},
                    "help": {"text": if finding.help.is_empty() { &finding.message } else { &finding.help }},
                }));
                index
            });
            let mut result = json!({
                "ruleId": finding.rule, "ruleIndex": index,
                "level": if finding.severity == Severity::Info { "note" } else { finding.severity.as_str() },
                "message": {"text": finding.message},
                "locations": [{"physicalLocation": {
                    "artifactLocation": {"uri": finding.file_path},
                    "region": {"startLine": finding.line.max(1), "startColumn": finding.column.max(1)}
                }}],
            });
            if let Some(change) = &finding.change_context {
                result["properties"] = json!({"changeContext": change});
            }
            result
        }).collect::<Vec<_>>();
        json!({
            "$schema": "https://raw.githubusercontent.com/oasis-tcs/sarif-spec/master/Schemata/sarif-schema-2.1.0.json",
            "version": "2.1.0",
            "runs": [{
                "tool": {"driver": {
                    "name": env!("CARGO_PKG_NAME"), "version": VERSION,
                    "informationUri": env!("CARGO_PKG_REPOSITORY"), "rules": descriptors
                }},
                "results": results
            }]
        })
    }

    pub fn write_human(&self, out: &mut impl Write, verbose: bool) -> io::Result<()> {
        writeln!(out, "{} {VERSION}", env!("CARGO_PKG_NAME"))?;
        if let Some(score) = self.score() {
            writeln!(out, "{score}/100  {}", self.score.label)?;
        } else {
            writeln!(out, "No quality score for this scan")?;
            if !self.coverage.failed_engines.is_empty() {
                let names = self
                    .coverage
                    .failed_engines
                    .iter()
                    .map(|e| e.as_str())
                    .collect::<Vec<_>>();
                writeln!(out, "Failed engines: {}", names.join(", "))?;
            } else if let Some(language) = &self.coverage.dominant_unsupported {
                writeln!(out, "Dominant unsupported language: {language}")?;
            }
        }
        for item in self.diagnostics() {
            writeln!(
                out,
                "{}:{}:{}  {}  {}  {}",
                item.file_path, item.line, item.column, item.severity, item.rule, item.message
            )?;
            if verbose && !item.help.is_empty() {
                writeln!(out, "  {}", item.help)?;
            }
        }
        for result in &self.results {
            if let Some(reason) = &result.skip_reason {
                writeln!(out, "{}: {}", result.engine, reason)?;
            }
        }
        if let Some(baseline) = &self.baseline {
            writeln!(
                out,
                "Baseline {}: {} accepted, {} new, {} stale",
                baseline.status, baseline.accepted, baseline.new, baseline.stale
            )?;
        }
        let summary = self.summary();
        writeln!(
            out,
            "{} files, {} errors, {} warnings, {} fixable ({})",
            self.coverage.supported_files,
            summary.errors,
            summary.warnings,
            summary.fixable,
            elapsed(self.elapsed_ms)
        )
    }

    pub fn summary(&self) -> Totals {
        let mut total = Totals::default();
        for diagnostic in self.diagnostics() {
            match diagnostic.severity {
                Severity::Error => total.errors += 1,
                Severity::Warning => total.warnings += 1,
                Severity::Info => {}
            }
            total.fixable += usize::from(diagnostic.fixable);
        }
        total
    }
}

// The CLI can stream diagnostics directly to stdout. Library consumers that
// need a JSON value use the same representation through Report::json.
impl Serialize for Report {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;

        let mut map = serializer.serialize_map(Some(12 + usize::from(self.baseline.is_some())))?;
        map.serialize_entry("schemaVersion", "1")?;
        map.serialize_entry("cliVersion", VERSION)?;
        map.serialize_entry("version", VERSION)?;
        map.serialize_entry("score", &self.score())?;
        let label = if self.coverage.scoreable {
            self.score.label
        } else {
            "not scored"
        };
        map.serialize_entry("label", label)?;
        map.serialize_entry("scoreable", &self.coverage.scoreable)?;
        map.serialize_entry("coverage", &self.coverage)?;
        map.serialize_entry("engines", &self.engine_summary())?;
        map.serialize_entry("engineDefinitions", &CATALOGUE.engine_definitions)?;
        map.serialize_entry("diagnostics", &Diagnostics(self))?;
        map.serialize_entry("findingAssessment", &assessment_summary(self.diagnostics()))?;
        let summary = self.summary();
        map.serialize_entry(
            "summary",
            &json!({
                "errors": summary.errors,
                "warnings": summary.warnings,
                "fixable": summary.fixable,
                "files": self.coverage.supported_files,
                "elapsed": elapsed(self.elapsed_ms),
            }),
        )?;
        if let Some(baseline) = &self.baseline {
            map.serialize_entry("baseline", baseline)?;
        }
        map.end()
    }
}

struct Diagnostics<'a>(&'a Report);

impl Serialize for Diagnostics<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.diagnostics().map(assessed))
    }
}

#[derive(Default)]
pub struct Totals {
    pub errors: usize,
    pub warnings: usize,
    pub fixable: usize,
}

fn elapsed(ms: f64) -> String {
    if ms < 1_000.0 {
        format!("{}ms", ms.round())
    } else {
        format!("{:.1}s", ms / 1_000.0)
    }
}

pub fn write_json(value: &impl Serialize, out: impl Write) -> Result<()> {
    let mut out = io::BufWriter::new(out);
    serde_json::to_writer(&mut out, value)?;
    writeln!(out)?;
    out.flush()?;
    Ok(())
}

const STYLE_RULES: &[&str] = &[
    "ai-slop/trivial-comment",
    "ai-slop/narrative-comment",
    "ai-slop/meta-comment",
    "ai-slop/console-leftover",
    "ai-slop/ts-directive",
    "ai-slop/unknown-directive",
    "complexity/file-too-large",
    "complexity/function-too-long",
    "complexity/deep-nesting",
    "complexity/too-many-params",
    "code-quality/duplicate-block",
    "eslint/no-empty",
    "eslint/no-unused-vars",
    "eslint/no-useless-escape",
    "eslint/no-unused-expressions",
    "unicorn/no-useless-fallback-in-spread",
    "unicorn/prefer-string-starts-ends-with",
    "unicorn/no-new-array",
    "unicorn/no-useless-spread",
];

const CONFIRMED: &[&str] = &[
    "ai-slop/hallucinated-import",
    "eslint/no-undef",
    "eslint/no-unreachable",
    "security/vulnerable-dependency",
];

fn assess(finding: &Diagnostic) -> (&'static str, &'static str, &'static str) {
    if CONFIRMED.contains(&finding.rule.as_str()) {
        ("confirmed-defect", "high", "confirmed defects")
    } else if finding.engine == EngineName::Security {
        let medium = matches!(
            finding.rule.as_str(),
            "security/innerhtml" | "security/dangerously-set-innerhtml"
        ) || finding.severity != Severity::Error;
        (
            "conservative-security",
            if medium { "medium" } else { "high" },
            "conservative security",
        )
    } else if STYLE_RULES.contains(&finding.rule.as_str())
        || matches!(finding.engine, EngineName::Format | EngineName::CodeQuality)
    {
        ("style-policy", "medium", "style/policy")
    } else if finding.engine == EngineName::AiSlop {
        (
            "ai-slop-indicator",
            if finding.severity == Severity::Error {
                "high"
            } else {
                "medium"
            },
            "AI-slop indicators",
        )
    } else if finding.severity == Severity::Error {
        ("confirmed-defect", "high", "confirmed defects")
    } else {
        ("style-policy", "medium", "style/policy")
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Assessed<'a> {
    #[serde(flatten)]
    finding: &'a Diagnostic,
    assessment: Assessment,
    score_impact: &'static scoring::RuleImpact,
    force_fixable: bool,
}

#[derive(Serialize)]
struct Assessment {
    kind: &'static str,
    confidence: &'static str,
    label: &'static str,
}

fn assessed(finding: &Diagnostic) -> Assessed<'_> {
    let (kind, confidence, label) = assess(finding);
    let force_fixable = !finding.fixable
        && (matches!(
            finding.rule.as_str(),
            "knip/files" | "knip/dependencies" | "knip/devDependencies"
        ) || (finding.rule == "security/vulnerable-dependency"
            && matches!(finding.detail.as_deref(), Some("npm" | "pnpm")))
            || (finding.rule.starts_with("expo-doctor/")
                && finding.rule != "expo-doctor/config-error"));
    Assessed {
        finding,
        assessment: Assessment {
            kind,
            confidence,
            label,
        },
        score_impact: scoring::impact(&finding.rule),
        force_fixable,
    }
}

fn assessment_summary<'a>(diagnostics: impl Iterator<Item = &'a Diagnostic>) -> Value {
    let mut counts = BTreeMap::from([
        ("confirmed-defect", 0),
        ("conservative-security", 0),
        ("style-policy", 0),
        ("ai-slop-indicator", 0),
    ]);
    let mut levels = BTreeMap::from([("high", 0), ("medium", 0), ("low", 0)]);
    let mut rows: Vec<(&str, &str, [usize; 5])> = Vec::new();
    for diagnostic in diagnostics {
        let (kind, confidence, label) = assess(diagnostic);
        *counts.entry(kind).or_default() += 1;
        *levels.entry(confidence).or_default() += 1;
        let aggregate =
            if let Some(index) = rows.iter().position(|(existing, _, _)| *existing == kind) {
                &mut rows[index].2
            } else {
                rows.push((kind, label, [0; 5]));
                &mut rows.last_mut().expect("new aggregate").2
            };
        aggregate[0] += 1;
        aggregate[match diagnostic.severity {
            Severity::Error => 1,
            Severity::Warning => 2,
            Severity::Info => 3,
        }] += 1;
        aggregate[4] += usize::from(diagnostic.fixable);
    }
    rows.sort_by_key(|(_, _, counts)| std::cmp::Reverse(counts[0]));
    let rows = rows.into_iter().map(|(kind, label, [count, errors, warnings, info, fixable])|
        json!({"kind":kind,"label":label,"count":count,"errors":errors,"warnings":warnings,"info":info,"fixable":fixable}))
        .collect::<Vec<_>>();
    json!({"rows":rows,"byKind":counts,"byConfidence":levels})
}
