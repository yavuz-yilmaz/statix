use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Component, Path};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::discovery::normalized_path;
use crate::model::{Diagnostic, EngineName, EngineResult, Severity};

pub const DEFAULT_PATH: &str = ".slopdetector/ci-baseline.json";

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Entry {
    pub rule: String,
    pub engine: EngineName,
    pub file: String,
    pub fingerprint: String,
    pub count: usize,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Baseline {
    pub version: u8,
    pub entries: Vec<Entry>,
}

impl Default for Baseline {
    fn default() -> Self {
        Self {
            version: 1,
            entries: Vec::new(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Summary {
    pub path: String,
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub accepted: usize,
    pub new: usize,
    pub stale: usize,
}

type Key = (String, String, String);

impl Entry {
    fn key(&self) -> Key {
        (
            self.file.clone(),
            self.rule.clone(),
            self.fingerprint.clone(),
        )
    }
}

pub fn load(path: &Path) -> Result<Option<Baseline>> {
    let source = match fs::read_to_string(path) {
        Ok(source) => source,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let baseline: Baseline = serde_json::from_str(&source).context("invalid CI baseline JSON")?;
    ensure!(
        baseline.version == 1,
        "unsupported baseline version {}",
        baseline.version
    );
    ensure!(
        baseline.entries.iter().all(|entry| entry.count > 0),
        "baseline counts must be positive"
    );
    Ok(Some(baseline))
}

pub fn write(path: &Path, baseline: &Baseline) -> Result<()> {
    ensure!(
        !path
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("baseline.json")),
        "choose a CI baseline path distinct from the hook score baseline"
    );
    let parent = path.parent().context("missing baseline directory")?;
    fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(temporary.as_file_mut(), baseline)?;
    temporary.write_all(b"\n")?;
    temporary
        .persist(path)
        .with_context(|| format!("saving baseline at {}", path.display()))?;
    Ok(())
}

pub fn complete_engines(results: &[EngineResult]) -> HashSet<EngineName> {
    results
        .iter()
        .filter(|result| !result.failed && !result.skipped && result.missing_tools.is_empty())
        .map(|result| result.engine)
        .collect()
}

fn fingerprint(text: &str) -> String {
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let hash = Sha256::digest(normalized);
    let prefix = u64::from_be_bytes(hash[..8].try_into().expect("SHA-256 prefix"));
    format!("{prefix:016x}")
}

struct Source {
    text: String,
    starts: Vec<usize>,
    occurrences: Option<HashMap<String, usize>>,
}

impl Source {
    fn line(&self, number: usize) -> Option<&str> {
        let start = *self.starts.get(number - 1)?;
        let end = self
            .starts
            .get(number)
            .map_or(self.text.len(), |next| next - 1);
        Some(&self.text[start..end])
    }

    fn count(&mut self, hash: &str) -> usize {
        let occurrences = self.occurrences.get_or_insert_with(|| {
            let mut counts = HashMap::new();
            for line in self.text.split('\n') {
                *counts.entry(fingerprint(line)).or_default() += 1;
            }
            counts
        });
        occurrences.get(hash).copied().unwrap_or_default()
    }
}

fn read_source(root: &Path, file: &str) -> Option<Source> {
    let file = Path::new(file);
    if file
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return None;
    }
    let file = root.join(file).canonicalize().ok()?;
    if !file.starts_with(root) {
        return None;
    }
    let text = fs::read_to_string(file).ok()?;
    let starts = std::iter::once(0)
        .chain(text.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    Some(Source {
        text,
        starts,
        occurrences: None,
    })
}

fn make_entry(
    diagnostic: &Diagnostic,
    root: &Path,
    sources: &mut HashMap<String, Option<Source>>,
) -> Entry {
    let path = Path::new(&diagnostic.file_path);
    let file = normalized_path(path.strip_prefix(root).unwrap_or(path));
    let hash = if diagnostic.line == 0 {
        format!("message:{}", fingerprint(&diagnostic.message))
    } else {
        let source = sources
            .entry(file.clone())
            .or_insert_with(|| read_source(root, &file));
        let line = source
            .as_ref()
            .and_then(|source| source.line(diagnostic.line))
            .unwrap_or("");
        fingerprint(line)
    };
    Entry {
        rule: diagnostic.rule.clone(),
        engine: diagnostic.engine,
        file,
        fingerprint: hash,
        count: 1,
    }
}

pub fn build(root: &Path, results: &[EngineResult]) -> Baseline {
    let mut sources = HashMap::new();
    let mut entries: BTreeMap<Key, Entry> = BTreeMap::new();
    for diagnostic in results.iter().flat_map(|engine| &engine.diagnostics) {
        let entry = make_entry(diagnostic, root, &mut sources);
        entries
            .entry(entry.key())
            .and_modify(|entry| entry.count += 1)
            .or_insert(entry);
    }
    Baseline {
        version: 1,
        entries: entries.into_values().collect(),
    }
}

pub fn apply(
    root: &Path,
    path: &Path,
    results: &mut [EngineResult],
    scope: Option<&HashSet<String>>,
) -> (Summary, Vec<Entry>) {
    let (baseline, status, reason) = match load(path) {
        Ok(Some(baseline)) => (baseline, "ok", None),
        Ok(None) => (Baseline::default(), "missing", None),
        Err(error) => (Baseline::default(), "invalid", Some(error.to_string())),
    };
    let successful = complete_engines(results);
    let failed = results
        .iter()
        .filter(|result| result.failed)
        .map(|result| result.engine)
        .collect::<HashSet<_>>();
    let mut remaining = HashMap::new();
    for entry in baseline
        .entries
        .iter()
        .filter(|entry| !failed.contains(&entry.engine))
    {
        *remaining.entry(entry.key()).or_insert(0) += entry.count;
    }
    let mut sources = HashMap::new();
    let mut reported: HashMap<Key, usize> = HashMap::new();
    let mut accepted = 0;
    let mut new = 0;
    for diagnostic in results
        .iter_mut()
        .flat_map(|result| &mut result.diagnostics)
    {
        let key = make_entry(diagnostic, root, &mut sources).key();
        *reported.entry(key.clone()).or_default() += 1;
        if let Some(left) = remaining.get_mut(&key).filter(|left| **left > 0) {
            *left -= 1;
            diagnostic.baselined = Some(true);
            accepted += 1;
        } else if diagnostic.severity != Severity::Info {
            new += 1;
        }
    }
    let mut stale = Vec::new();
    for mut entry in baseline.entries {
        if scope.is_some_and(|files| !files.contains(&entry.file))
            || !successful.contains(&entry.engine)
        {
            continue;
        }
        let key = entry.key();
        let Some(left) = remaining.get_mut(&key) else {
            continue;
        };
        let available = (*left).min(entry.count);
        *left -= available;
        if available == 0 {
            continue;
        }
        let source = sources
            .entry(entry.file.clone())
            .or_insert_with(|| read_source(root, &entry.file));
        let count = if entry.fingerprint.is_empty() || entry.fingerprint.starts_with("message:") {
            let in_process = matches!(
                entry.engine,
                EngineName::Architecture | EngineName::AiSlop | EngineName::CodeQuality
            ) && !entry.rule.starts_with("knip/");
            if in_process || source.is_none() {
                available
            } else {
                0
            }
        } else {
            let occurrences = source
                .as_mut()
                .map_or(0, |source| source.count(&entry.fingerprint));
            let unreported = occurrences.saturating_sub(reported.get(&key).copied().unwrap_or(0));
            available.saturating_sub(unreported)
        };
        if count > 0 {
            entry.count = count;
            stale.push(entry);
        }
    }
    (
        Summary {
            path: normalized_path(path.strip_prefix(root).unwrap_or(path)),
            status,
            reason,
            accepted,
            new,
            stale: stale.iter().map(|entry| entry.count).sum(),
        },
        stale,
    )
}

pub fn prune(baseline: Baseline, stale: Vec<Entry>) -> Baseline {
    let mut counts = HashMap::new();
    for entry in stale {
        *counts.entry(entry.key()).or_insert(0) += entry.count;
    }
    Baseline {
        version: 1,
        entries: baseline
            .entries
            .into_iter()
            .filter_map(|mut entry| {
                if let Some(count) = counts.get_mut(&entry.key()) {
                    let drop = (*count).min(entry.count);
                    *count -= drop;
                    entry.count -= drop;
                }
                (entry.count > 0).then_some(entry)
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_index_and_stale_counts_preserve_whitespace_and_repetitions() {
        let root = tempfile::tempdir().unwrap();
        let text = "  çağrı(  1 )\r\nçağrı( 1 )\nother\n";
        fs::write(root.path().join("lib.rs"), text).unwrap();
        let mut source = read_source(root.path(), "lib.rs").unwrap();
        for (i, line) in text.split('\n').enumerate() {
            assert_eq!(source.line(i + 1), Some(line));
        }
        assert_eq!(source.line(5), None);
        assert_eq!(source.count(&fingerprint("çağrı( 1 )")), 2);
        assert_eq!(source.count(&fingerprint("other")), 1);
        assert_eq!(source.count(&fingerprint("")), 1);
        assert_eq!(source.count(&fingerprint("missing")), 0);
        assert_eq!(fingerprint(""), "e3b0c44298fc1c14");
    }
}
