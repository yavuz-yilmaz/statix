use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::model::{EngineName, Severity};

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Config {
    pub version: u32,
    pub exclude: Vec<String>,
    pub include: Vec<String>,
    pub engines: BTreeMap<EngineName, bool>,
    pub quality: Quality,
    pub lint: Lint,
    pub security: Security,
    pub imports: Value,
    pub scoring: Scoring,
    pub ci: Ci,
    pub fix: Fix,
    pub rules: BTreeMap<String, RuleSeverity>,
    pub overrides: Vec<FileOverride>,
    #[serde(skip)]
    policy_matchers: Vec<globset::GlobSet>,
    #[serde(skip)]
    pub config_dir: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: 1,
            exclude: ["node_modules", ".git", "dist", "build", "coverage"]
                .map(str::to_owned)
                .to_vec(),
            include: Vec::new(),
            engines: EngineName::ALL
                .into_iter()
                .map(|engine| (engine, engine != EngineName::Architecture))
                .collect(),
            quality: Quality::default(),
            lint: Lint::default(),
            security: Security::default(),
            imports: json!({"provided": []}),
            scoring: Scoring::default(),
            ci: Ci::default(),
            fix: Fix::default(),
            rules: BTreeMap::new(),
            overrides: Vec::new(),
            policy_matchers: Vec::new(),
            config_dir: None,
        }
    }
}

impl Config {
    pub fn enabled(&self, engine: EngineName) -> bool {
        self.engines
            .get(&engine)
            .copied()
            .unwrap_or(engine != EngineName::Architecture)
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleSeverity {
    Error,
    Warning,
    Off,
}

impl RuleSeverity {
    pub fn apply(self, severity: &mut Severity) -> bool {
        *severity = match self {
            Self::Error => Severity::Error,
            Self::Warning => Severity::Warning,
            Self::Off => return false,
        };
        true
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FileOverride {
    pub files: Vec<String>,
    pub rules: BTreeMap<String, RuleSeverity>,
    pub quality: Option<QualityOverride>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct QualityOverride {
    pub max_function_loc: Option<usize>,
    pub max_file_loc: Option<usize>,
    pub max_nesting: Option<usize>,
    pub max_params: Option<usize>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Quality {
    pub max_function_loc: usize,
    pub max_file_loc: usize,
    pub max_nesting: usize,
    pub max_params: usize,
    pub knip: String,
}

impl Default for Quality {
    fn default() -> Self {
        Self {
            max_function_loc: 80,
            max_file_loc: 400,
            max_nesting: 5,
            max_params: 6,
            knip: "auto".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Lint {
    pub ruff: String,
    #[serde(skip)]
    pub ruff_explicit: bool,
    pub typecheck: bool,
    pub expo_doctor: bool,
    pub csharp: Value,
    pub cpp: Value,
}

impl Default for Lint {
    fn default() -> Self {
        Self {
            ruff: "packaged".into(),
            ruff_explicit: false,
            typecheck: false,
            expo_doctor: false,
            csharp: json!({
                "projectEvaluation": false, "jb": true, "roslynator": true,
                "jbSeverityFloor": "WARNING", "jbExcludeTypes": ["InconsistentNaming"]
            }),
            cpp: json!({
                "cppcheck": true, "clangTidy": true, "cppcheckEnable": "warning,performance,portability",
                "jb": false, "jbSeverityFloor": "WARNING", "jbExcludeTypes": []
            }),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Security {
    pub audit: bool,
    pub audit_timeout: u64,
    pub jvm: Value,
}

impl Default for Security {
    fn default() -> Self {
        Self {
            audit: true,
            audit_timeout: 25_000,
            jvm: Value::Null,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Scoring {
    pub weights: BTreeMap<String, f64>,
    pub thresholds: Thresholds,
    pub smoothing: f64,
    pub max_per_rule: f64,
}

impl Default for Scoring {
    fn default() -> Self {
        Self {
            weights: [
                ("format", 0.3),
                ("lint", 0.6),
                ("code-quality", 0.8),
                ("ai-slop", 1.0),
                ("architecture", 1.0),
                ("security", 1.5),
            ]
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
            thresholds: Thresholds::default(),
            smoothing: 5.0,
            max_per_rule: 40.0,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Thresholds {
    pub good: f64,
    pub ok: f64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            good: 75.0,
            ok: 50.0,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Ci {
    pub fail_below: f64,
    pub fail_on_missing_tools: bool,
    pub baseline: Option<PathBuf>,
}

impl Default for Ci {
    fn default() -> Self {
        Self {
            fail_below: 70.0,
            fail_on_missing_tools: false,
            baseline: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Fix {
    pub checks: Vec<String>,
    pub check_timeout_ms: u64,
}

impl Default for Fix {
    fn default() -> Self {
        Self {
            checks: Vec::new(),
            check_timeout_ms: 120_000,
        }
    }
}

pub(crate) const PROJECT_DIR: &str = ".statix";
const UPSTREAM_PROJECT_DIR: &str = ".aislop";

pub(crate) fn project_file(root: &Path, name: &str) -> PathBuf {
    let path = root.join(PROJECT_DIR).join(name);
    let legacy = root.join(".slopdetector").join(name);
    if !path.exists() && legacy.exists() {
        return legacy;
    }
    let upstream_path = root.join(UPSTREAM_PROJECT_DIR).join(name);
    if !path.exists() && upstream_path.exists() {
        upstream_path
    } else {
        path
    }
}

pub fn find_config_dir(start: &Path) -> Option<PathBuf> {
    start.ancestors().find_map(|directory| {
        for name in [PROJECT_DIR, ".slopdetector"] {
            let current = directory.join(name);
            if ["config", "rules"]
                .into_iter()
                .any(|stem| yaml_file(&current, stem).is_file())
            {
                return Some(current);
            }
        }
        let upstream = directory.join(UPSTREAM_PROJECT_DIR);
        upstream.is_dir().then_some(upstream)
    })
}

pub fn yaml_file(dir: &Path, stem: &str) -> PathBuf {
    let preferred = dir.join(format!("{stem}.yml"));
    let alternate = dir.join(format!("{stem}.yaml"));
    if !preferred.exists() && alternate.exists() {
        alternate
    } else {
        preferred
    }
}

pub fn load(start: &Path) -> Result<Config> {
    let Some(dir) = find_config_dir(start) else {
        return Ok(Config::default());
    };
    let path = yaml_file(&dir, "config");
    let mut config = Config::default();
    if path.exists() {
        let root = dir
            .ancestors()
            .find(|ancestor| ancestor.join(".git").exists())
            .unwrap_or(&dir);
        match load_chain(&path, &root.canonicalize()?, &mut HashSet::new(), 0) {
            Ok(raw) => config = decode(raw)?,
            Err(error) => eprintln!(
                "Failed to parse {}: {error:#}\nUsing default configuration.",
                path.display()
            ),
        }
    }

    config.config_dir = Some(dir);
    config.policy_matchers = config
        .overrides
        .iter()
        .map(|entry| crate::discovery::matcher(&entry.files, false))
        .collect();
    Ok(config)
}

fn decode(mut raw: Value) -> Result<Config> {
    let ruff_explicit = raw.pointer("/lint/ruff").is_some();
    if let Some(ruff) = raw.pointer("/lint/ruff") {
        ensure!(
            matches!(ruff.as_str(), Some("packaged" | "project")),
            "Invalid lint.ruff. Choose packaged or project."
        );
    }
    if let Some(jvm) = raw.pointer("/security/jvm") {
        validate_jvm(jvm)?;
    }
    if let Some(engines) = raw.get_mut("engines").and_then(Value::as_object_mut) {
        engines.retain(|name, _| EngineName::ALL.iter().any(|engine| name == engine.as_str()));
    }
    if let Some(weights) = raw
        .pointer_mut("/scoring/weights")
        .and_then(Value::as_object_mut)
    {
        for (engine, value) in Scoring::default().weights {
            weights.entry(engine).or_insert_with(|| json!(value));
        }
    }
    if let Some(checks) = raw.pointer_mut("/fix/checks")
        && checks.is_string()
    {
        *checks = json!([checks.take()]);
    }
    let Ok(mut config) = serde_json::from_value::<Config>(raw) else {
        return Ok(Config::default());
    };
    if validate(&config).is_err() {
        return Ok(Config::default());
    }
    config.lint.ruff_explicit = ruff_explicit;
    Ok(config)
}

fn validate_jvm(value: &Value) -> Result<()> {
    let properties = value
        .as_object()
        .context("Invalid security.jvm configuration: expected an object")?;
    for (key, value) in properties {
        let valid = match key.as_str() {
            "spotbugs" | "findSecBugs" | "dependencyCheck" | "updateData" => value.is_boolean(),
            "findSecBugsPlugin" | "dataDirectory" => {
                value.as_str().is_some_and(|text| !text.is_empty())
            }
            "bytecode"
            | "dependencies"
            | "classpath"
            | "spotbugsReports"
            | "dependencyCheckReports" => value.as_array().is_some_and(|values| {
                values
                    .iter()
                    .all(|value| value.as_str().is_some_and(|text| !text.is_empty()))
            }),
            "timeout" => value
                .as_u64()
                .is_some_and(|value| (1..=3_600_000).contains(&value)),
            _ => false,
        };
        ensure!(valid, "Invalid security.jvm configuration: {key}");
    }
    Ok(())
}

fn load_chain(
    path: &Path,
    root: &Path,
    active: &mut HashSet<PathBuf>,
    depth: usize,
) -> Result<Value> {
    ensure!(depth <= 5, "configuration extends depth exceeded five");
    let path = path
        .canonicalize()
        .with_context(|| format!("configuration file {}", path.display()))?;
    ensure!(
        path.starts_with(root),
        "configuration extends must stay inside {}",
        root.display()
    );
    let info = path.metadata()?;
    ensure!(
        info.is_file() && info.len() <= 1_048_576,
        "configuration must be a regular file of at most 1 MiB"
    );
    ensure!(
        active.insert(path.clone()),
        "circular configuration extends in {}",
        path.display()
    );
    let source = fs::read_to_string(&path)?;
    let own: Value = serde_yaml::from_str(&source)?;
    if own.is_null() {
        active.remove(&path);
        return Ok(json!({}));
    }
    let Value::Object(mut own) = own else {
        bail!("configuration must be a mapping")
    };
    let refs = match own.remove("extends") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(reference)) => vec![reference],
        Some(Value::Array(refs)) => refs
            .into_iter()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_owned)
                    .context("extends must contain relative path strings")
            })
            .collect::<Result<Vec<_>>>()?,
        _ => bail!("extends must be a relative path or a list of relative paths"),
    };
    let mut merged = json!({});
    for reference in refs {
        let reference = reference.replace('\\', "/");
        ensure!(
            reference.starts_with("./") || reference.starts_with("../"),
            "extends must use a relative path"
        );
        let parent = path
            .parent()
            .context("missing configuration parent directory")?;
        merge(
            &mut merged,
            load_chain(&parent.join(reference), root, active, depth + 1)?,
        );
    }
    merge(&mut merged, Value::Object(own));
    active.remove(&path);
    Ok(merged)
}

fn merge(left: &mut Value, right: Value) {
    match (left, right) {
        (Value::Object(left), Value::Object(right)) => {
            right.into_iter().for_each(|(key, value)| {
                merge(left.entry(key).or_insert(Value::Null), value);
            })
        }
        (left, right) => *left = right,
    }
}

fn validate(config: &Config) -> Result<()> {
    ensure!(
        [
            config.quality.max_function_loc,
            config.quality.max_file_loc,
            config.quality.max_nesting,
            config.quality.max_params
        ]
        .iter()
        .all(|value| *value > 0),
        "quality limits must be positive"
    );
    ensure!(
        matches!(config.quality.knip.as_str(), "auto" | "always" | "off"),
        "quality.knip must be auto, always or off"
    );
    ensure!(
        matches!(config.lint.ruff.as_str(), "packaged" | "project"),
        "lint.ruff must be packaged or project"
    );
    ensure!(
        config.scoring.smoothing >= 0.0 && config.scoring.max_per_rule > 0.0,
        "invalid scoring limits"
    );
    ensure!(
        config.fix.check_timeout_ms > 0 && config.security.audit_timeout > 0,
        "tool timeouts must be positive"
    );
    ensure!(
        config
            .overrides
            .iter()
            .all(|item| !item.files.is_empty() && item.files.iter().all(|glob| !glob.is_empty())),
        "each override needs at least one file pattern"
    );
    Ok(())
}

impl Config {
    pub fn quality_for(&self, path: &str) -> Quality {
        let mut quality = self.quality.clone();
        for (index, entry) in self.overrides.iter().enumerate() {
            let matches = self.policy_matchers.get(index).map_or_else(
                || crate::discovery::matcher(&entry.files, false).is_match(path),
                |matcher| matcher.is_match(path),
            );
            if !matches {
                continue;
            }
            let Some(changes) = &entry.quality else {
                continue;
            };
            if let Some(value) = changes.max_function_loc {
                quality.max_function_loc = value;
            }
            if let Some(value) = changes.max_file_loc {
                quality.max_file_loc = value;
            }
            if let Some(value) = changes.max_nesting {
                quality.max_nesting = value;
            }
            if let Some(value) = changes.max_params {
                quality.max_params = value;
            }
        }
        quality
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_inheritance_merges_maps_and_replaces_arrays() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join(".aislop");
        fs::create_dir(&dir)?;
        fs::write(
            dir.join("base.yml"),
            "exclude: [x, y]\nquality: {maxParams: 2, maxNesting: 3}\n",
        )?;
        fs::write(
            dir.join("config.yaml"),
            "extends: ./base.yml\nexclude: []\nquality: {maxNesting: 8}\n",
        )?;
        let config = load(root.path())?;
        assert_eq!(config.exclude, Vec::<String>::new());
        assert_eq!(config.quality.max_params, 2);
        assert_eq!(config.quality.max_nesting, 8);
        Ok(())
    }

    #[test]
    fn config_matches_fallback_and_validates_tool_modes() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join(".aislop");
        fs::create_dir(&dir)?;
        let file = dir.join("config.yml");
        fs::write(&file, "security: [")?;
        assert!(load(root.path())?.security.audit);
        fs::write(&file, "quality: {maxParams: 0}")?;
        assert_eq!(load(root.path())?.quality.max_params, 6);
        fs::write(&file, "lint: {ruff: custom}")?;
        assert!(load(root.path()).is_err());
        fs::write(&file, "security: {jvm: {timeout: 0}}")?;
        assert!(load(root.path()).is_err());
        Ok(())
    }
    #[test]
    fn config_merges_weights_and_coerces_a_single_check() -> Result<()> {
        let settings = decode(json!({
            "scoring":{"weights":{"ai-slop":2}},
            "fix":{"checks":"cargo test"},
            "engines":{"future-engine":true,"format":false}
        }))?;
        assert_eq!(settings.scoring.weights["ai-slop"], 2.0);
        assert_eq!(settings.scoring.weights["format"], 0.3);
        assert_eq!(settings.fix.checks, ["cargo test"]);
        assert!(!settings.enabled(EngineName::Format));
        Ok(())
    }
}
