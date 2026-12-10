use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

use crate::config::Scoring;
use crate::model::{Diagnostic, EngineName, Severity};

const PERFECT_SCORE: f64 = 100.0;
const CAP_REFERENCE_FILES: f64 = 10.0;
const DENSITY_SCALE: f64 = 5.0;

#[derive(Debug, Deserialize, Serialize)]
pub struct RuleImpact {
    pub tier: String,
    #[serde(serialize_with = "serialize_multiplier")]
    pub multiplier: f64,
    pub rationale: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cap: Option<u32>,
}

fn serialize_multiplier<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
    if *value == 0.0 || *value == 1.0 {
        serializer.serialize_u8(*value as u8)
    } else {
        serializer.serialize_f64(*value)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Catalogue {
    pub source_commit: String,
    pub catalog: BTreeMap<EngineName, Vec<String>>,
    pub engine_definitions: Value,
    pub labels: HashMap<String, String>,
    score_impacts: HashMap<String, RuleImpact>,
    wildcards: BTreeMap<String, RuleImpact>,
    default_impact: RuleImpact,
}

pub static CATALOGUE: LazyLock<Catalogue> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../data/upstream-rules.json"))
        .expect("pinned upstream rule catalogue must be valid JSON")
});

pub fn impact(rule: &str) -> &'static RuleImpact {
    CATALOGUE
        .score_impacts
        .get(rule)
        .or_else(|| {
            CATALOGUE
                .wildcards
                .iter()
                .find_map(|(prefix, impact)| rule.starts_with(prefix).then_some(impact))
        })
        .unwrap_or(&CATALOGUE.default_impact)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Score {
    pub score: i32,
    pub label: &'static str,
}

pub fn calculate<'a>(
    diagnostics: impl IntoIterator<Item = &'a Diagnostic>,
    source_count: usize,
    settings: &Scoring,
) -> Score {
    let mut deductions = BTreeMap::<(EngineName, &str), f64>::new();
    let mut files = HashSet::new();
    for diagnostic in diagnostics {
        let severity = match diagnostic.severity {
            Severity::Error => 3.0,
            Severity::Warning => 1.0,
            Severity::Info => 0.25,
        };
        let weight = settings
            .weights
            .get(diagnostic.engine.as_str())
            .copied()
            .unwrap_or(1.0);
        *deductions
            .entry((diagnostic.engine, &diagnostic.rule))
            .or_default() += severity * weight * impact(&diagnostic.rule).multiplier;
        if source_count == 0 && !diagnostic.file_path.is_empty() {
            files.insert(&diagnostic.file_path);
        }
    }
    if deductions.is_empty() {
        return Score {
            score: 100,
            label: "Healthy",
        };
    }
    let file_count = (if source_count > 0 {
        source_count
    } else {
        files.len().max(1)
    }) as f64;
    let cap_scale = (file_count / CAP_REFERENCE_FILES).max(1.0);
    let deductions = deductions
        .into_iter()
        .map(|((_, rule), deduction)| {
            let cap = impact(rule).cap.map_or(settings.max_per_rule, |cap| {
                f64::from(cap).min(settings.max_per_rule)
            });
            deduction.min(cap * cap_scale)
        })
        .sum::<f64>();
    let scaled = deductions / (file_count + settings.smoothing) * DENSITY_SCALE;
    let points = (PERFECT_SCORE
        - PERFECT_SCORE * scaled.ln_1p() / (PERFECT_SCORE + scaled).ln_1p())
    .round()
    .max(0.0);
    let label = if points >= settings.thresholds.good {
        "Healthy"
    } else if points >= settings.thresholds.ok {
        "Needs Work"
    } else {
        "Critical"
    };
    Score {
        score: points as i32,
        label,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gives_the_original_score_for_the_swallowed_exception_fixture() {
        let prefix = |rule: &str, severity| {
            Diagnostic::new(EngineName::AiSlop, rule, severity, "main.py", 7, 0, "", "")
        };
        let diagnostics = [
            prefix("ai-slop/swallowed-exception", Severity::Error),
            prefix("ai-slop/python-broad-except", Severity::Warning),
        ];
        assert_eq!(
            calculate(&diagnostics, 1, &Scoring::default()),
            Score {
                score: 68,
                label: "Needs Work"
            }
        );
        assert_eq!(calculate([], 1, &Scoring::default()).score, 100);
    }

    #[test]
    fn larger_projects_reduce_penalty_for_the_same_finding() {
        let issue = Diagnostic::new(
            EngineName::AiSlop,
            "ai-slop/swallowed-exception",
            Severity::Error,
            "m.py",
            2,
            1,
            "",
            "",
        );
        assert!(
            calculate([&issue], 10, &Scoring::default()).score
                > calculate([&issue], 1, &Scoring::default()).score
        );
    }
}
