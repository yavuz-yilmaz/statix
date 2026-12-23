use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::ops::RangeInclusive;
use std::path::{Component, Path};
use std::process::Command;
use std::sync::LazyLock;

use anyhow::{Result, bail};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use rayon::prelude::*;
use regex::Regex;
use serde::Serialize;

use crate::config::Config;
use crate::model::{EngineName, Language, SourceFile};

const PRUNED: &[&str] = &[
    "node_modules",
    ".git",
    ".pnpm-store",
    ".yarn",
    "dist",
    "build",
    "out",
    "target",
    "coverage",
    "vendor",
    "vendors",
    "third_party",
    "third-party",
];

const EXCLUDED_SOURCE: &[&str] = &[
    "node_modules",
    "dist",
    "build",
    ".git",
    ".agents",
    ".pnpm-store",
    ".yarn",
    "bower",
    "bower_components",
    "jspm_packages",
    "schemaspy",
    "generated",
    "__generated__",
    "auto-generated",
    "vendor",
    "vendors",
    "_vendor",
    "vendored",
    "third_party",
    "third-party",
    "3rdparty",
    "examples",
    "example",
    "demos",
    "demo",
    "bench",
    "benches",
    "benchmarks",
    "fixtures",
    "fixture",
    "stories",
    "story",
    "storybook",
    "__stories__",
    "samples",
    "sample",
    "tutorials",
    "tutorial",
    "code_samples",
    "code-samples",
    "notebooks",
    "tests",
    "test",
    "testdata",
    "e2e",
    "__tests__",
    "__test__",
    "spec",
    "__mocks__",
    "test_data",
    ".next",
    ".nuxt",
    ".wasp",
    "coverage",
    ".turbo",
    "test-outputs",
    ".bundle",
];

const TEST_DIRECTORIES: &[&str] = &[
    "tests",
    "test",
    "__tests__",
    "__test__",
    "spec",
    "__mocks__",
    "test_data",
    "e2e",
];

static TEST_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:^|/)(?:[^/]*\.(?:test|spec|stor(?:y|ies))\.[^/]+",
        r"|test_[^/]+\.(?:py|rb|php|js|jsx|d\.ts|ts|tsx|java|c|cc|cpp|cxx)",
        r"|[^/]+_test\.(?:py|go|rb|php|js|jsx|d\.ts|ts|tsx|java|c|cc|cpp|cxx)",
        r"|[^/]+_tests\.(?:c|cc|cpp|cxx)|[^/]+Tests?\.cs|[^/]*Tests?/.*\.cs)$",
    ))
    .expect("constant test path regex")
});

static JVM_ROOT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|/)src/[^/]+/(?:java|kotlin|scala)/").expect("constant JVM path regex")
});

static GENERATED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\.(?:min|bundle)\.(?:js|css|mjs|cjs)$|(?:^|/)\.pnp(?:\.loader)?\.[mc]?js$")
        .expect("constant generated path regex")
});

static HUNK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@").expect("constant diff hunk regex")
});

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Full,
    Changes {
        base: Option<String>,
    },
    Staged,
}

impl Mode {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Changes { .. } => "changes",
            Self::Staged => "staged",
        }
    }

    pub fn base(&self) -> Option<&str> {
        match self {
            Self::Changes { base } => base.as_deref(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Coverage {
    pub dominant_unsupported: Option<String>,
    pub scoreable: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failed_engines: Vec<EngineName>,
    pub supported_files: usize,
    pub unsupported_files: usize,
}

impl Coverage {
    pub fn update(&mut self, failed: Vec<EngineName>) {
        self.failed_engines = failed;
        self.scoreable = self.failed_engines.is_empty()
            && self.supported_files > 0
            && !(self.unsupported_files >= 10 && self.unsupported_files > 3 * self.supported_files);
    }
}

pub struct Scope {
    pub declaration_count: usize,
    pub candidates: Vec<String>,
    pub project_candidates: Vec<String>,
    pub files: Vec<SourceFile>,
    pub test_files: Vec<SourceFile>,
    pub project_files: Vec<SourceFile>,
    pub project_tests: Vec<SourceFile>,
    pub coverage: Coverage,
    pub excludes: GlobSet,
}

impl Scope {
    pub fn languages(&self) -> Vec<&'static str> {
        self.files
            .iter()
            .chain(&self.test_files)
            .map(|file| file.language.as_str())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Role {
    Source(Language),
    Test(Language),
    Declaration,
    Unsupported(&'static str),
    Excluded(&'static str),
}

pub fn collect(root: &Path, config: &Config, mode: &Mode) -> Result<Scope> {
    let (ignore, excludes) = ignore_matchers(root, &config.exclude);
    let include = matcher(&config.include, false);
    let raw = enumerate(root)?;
    let mut scoped = match mode {
        Mode::Full => None,
        _ => Some(scoped_paths(root, mode)?),
    };
    let mut project_candidates = Vec::new();
    let mut candidates = Vec::new();
    let mut classified = Vec::new();
    let mut declaration_count = 0;
    for path in raw {
        let is_scoped = scoped
            .as_mut()
            .is_none_or(|selected| selected.remove(&path));
        if is_scoped {
            candidates.push(path.clone());
        }
        let role = role(&path, &include, &ignore, &excludes);
        if path.ends_with(".d.ts") && matches!(role, Role::Source(_) | Role::Declaration) {
            declaration_count += 1;
        }
        if !matches!(role, Role::Excluded(_)) {
            classified.push((path.clone(), role, is_scoped));
        }
        project_candidates.push(path);
    }

    let read = classified
        .par_iter()
        .filter_map(|(path, role, is_scoped)| {
            let language = match role {
                Role::Source(language) | Role::Test(language) => *language,
                Role::Declaration => Language::TypeScript,
                Role::Unsupported(_) | Role::Excluded(_) => return None,
            };
            let bytes = fs::read(root.join(path)).ok()?;
            let text = String::from_utf8(bytes)
                .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
            Some((
                SourceFile {
                    path: path.clone(),
                    language,
                    text,
                },
                *role,
                *is_scoped,
            ))
        })
        .collect::<Vec<_>>();
    let mut files = Vec::new();
    let mut test_files = Vec::new();
    let mut project_files = Vec::new();
    let mut project_tests = Vec::new();
    let mut coverage = Coverage::default();
    for (file, role, is_scoped) in read {
        match role {
            Role::Source(_) | Role::Test(_) => coverage.supported_files += 1,
            _ => {}
        }
        if matches!(role, Role::Test(_)) {
            if is_scoped {
                test_files.push(file.clone());
            }
            project_tests.push(file);
        } else {
            if is_scoped && matches!(role, Role::Source(_)) {
                files.push(file.clone());
            }
            project_files.push(file);
        }
    }
    let mut unsupported_counts = Vec::new();
    for (_, role, _) in classified {
        if let Role::Unsupported(language) = role {
            coverage.unsupported_files += 1;
            if let Some((_, count)) = unsupported_counts
                .iter_mut()
                .find(|(key, _)| *key == language)
            {
                *count += 1;
            } else {
                unsupported_counts.push((language, 1));
            }
        }
    }
    coverage.dominant_unsupported = unsupported_counts
        .into_iter()
        .rev()
        .max_by_key(|(_, count)| *count)
        .map(|(language, _)| language.to_owned());
    coverage.update(Vec::new());
    Ok(Scope {
        declaration_count,
        candidates,
        project_candidates,
        files,
        test_files,
        project_files,
        project_tests,
        coverage,
        excludes,
    })
}

fn role(path: &str, include: &GlobSet, ignore: &GlobSet, excludes: &GlobSet) -> Role {
    let lower = path.to_ascii_lowercase();
    let path_for_dirs = JVM_ROOT
        .find(&lower)
        .map_or(lower.as_str(), |m| &lower[..m.end()]);
    let dirs = path_for_dirs.rsplit_once('/').map_or("", |(dirs, _)| dirs);
    let test = TEST_PATH.is_match(path);
    let declaration = path.ends_with(".d.ts") && !test;
    if dirs.split('/').any(|dir| {
        EXCLUDED_SOURCE.contains(&dir)
            && !(test && TEST_DIRECTORIES.contains(&dir))
            && !(declaration && matches!(dir, "generated" | "__generated__" | "auto-generated"))
    }) {
        return Role::Excluded("builtin-directory");
    }
    if GENERATED.is_match(path) {
        return Role::Excluded("generated");
    }
    if !include.is_empty() && !include.is_match(path) {
        return Role::Excluded("include-filter");
    }
    if ignore.is_match(path) {
        return Role::Excluded("statixignore");
    }
    if excludes.is_match(path) {
        return Role::Excluded("user-exclude");
    }
    if declaration
        && dirs
            .split('/')
            .any(|dir| matches!(dir, "generated" | "__generated__" | "auto-generated"))
    {
        return Role::Declaration;
    }
    match (Language::from_path(path), test) {
        (Some(language), true) => Role::Test(language),
        (Some(language), false) => Role::Source(language),
        (None, false) => {
            unsupported_language(path).map_or(Role::Excluded("extension"), Role::Unsupported)
        }
        (None, true) => Role::Excluded("extension"),
    }
}

fn unsupported_language(path: &str) -> Option<&'static str> {
    Some(match Path::new(path).extension()?.to_str()? {
        "swift" => "Swift",
        "kt" | "kts" => "Kotlin",
        "m" | "mm" => "Objective-C",
        "dart" => "Dart",
        "ex" | "exs" => "Elixir",
        "erl" => "Erlang",
        "hs" => "Haskell",
        "clj" | "cljs" => "Clojure",
        "lua" => "Lua",
        "jl" => "Julia",
        "zig" => "Zig",
        "nim" => "Nim",
        "ml" => "OCaml",
        "fs" => "F#",
        "sol" => "Solidity",
        "groovy" => "Groovy",
        _ => return None,
    })
}

pub fn matcher(patterns: &[String], anywhere_dotfile: bool) -> GlobSet {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let pattern = pattern.trim();
        let normalized = pattern
            .strip_prefix("./")
            .unwrap_or(pattern)
            .trim_end_matches('/');
        if normalized.is_empty() || normalized.len() > 256 {
            if !anywhere_dotfile && matches!(pattern, "" | "./") {
                builder.add(GlobBuilder::new("**").build().expect("default glob"));
            }
            continue;
        }
        let normal = if normalized == "." && !anywhere_dotfile {
            "**"
        } else {
            normalized
        };
        let has_glob = normal.contains(['*', '?', '[', '{']);
        let prefix =
            if anywhere_dotfile && normal.starts_with('.') && !normal.contains('/') && !has_glob {
                format!("**/{normal}")
            } else {
                normal.to_owned()
            };
        for glob in
            std::iter::once(prefix.clone()).chain((!has_glob).then(|| format!("{prefix}/**")))
        {
            if let Ok(glob) = GlobBuilder::new(&glob).literal_separator(true).build() {
                builder.add(glob);
            }
        }
    }
    builder.build().unwrap_or_else(|_| GlobSet::empty())
}

pub fn ignore_matchers(root: &Path, excludes: &[String]) -> (GlobSet, GlobSet) {
    let mut ignored = Vec::new();
    for name in [".statixignore", ".slopdetectorignore", ".aislopignore"] {
        let path = root.join(name);
        if fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file())
            && let Ok(source) = fs::read_to_string(path)
        {
            ignored.extend(
                source
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty() && !line.starts_with('#'))
                    .map(str::to_owned),
            );
        }
    }
    (matcher(&ignored, true), matcher(excludes, true))
}

pub fn normalized_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/")
}

fn safe_relative(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with("..")
        && Path::new(path)
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

fn regular_project_file(root: &Path, relative: &str) -> bool {
    if !safe_relative(relative) {
        return false;
    }
    let path = root.join(relative);
    fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file())
        && path
            .canonicalize()
            .is_ok_and(|absolute| absolute.starts_with(root))
}

fn enumerate(root: &Path) -> Result<Vec<String>> {
    let paths = if let Some(git) = git_list(
        root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    ) {
        git
    } else {
        WalkBuilder::new(root)
            .standard_filters(false)
            .follow_links(false)
            .filter_entry(|entry| {
                entry.depth() == 0
                    || !entry.file_type().is_some_and(|kind| kind.is_dir())
                    || !PRUNED.contains(
                        &entry
                            .file_name()
                            .to_string_lossy()
                            .to_ascii_lowercase()
                            .as_str(),
                    )
            })
            .build()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
            .filter_map(|entry| entry.path().strip_prefix(root).ok().map(normalized_path))
            .collect()
    };
    let mut paths = paths
        .into_par_iter()
        .filter(|path| {
            !path.rsplit_once('/').is_some_and(|(dirs, _)| {
                dirs.split('/')
                    .any(|dir| PRUNED.contains(&dir.to_ascii_lowercase().as_str()))
            }) && regular_project_file(root, path)
        })
        .collect::<Vec<_>>();
    paths.sort_unstable();
    paths.dedup();
    Ok(paths)
}

fn git_list(root: &Path, args: &[&str]) -> Option<Vec<String>> {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .ok()?;
    output.status.success().then(|| {
        output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|name| !name.is_empty())
            .filter_map(|bytes| std::str::from_utf8(bytes).ok().map(str::to_owned))
            .collect()
    })
}

fn verify_ref(root: &Path, rev: &str) -> bool {
    git_list(
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ],
    )
    .is_some()
}

pub fn scoped_paths(root: &Path, mode: &Mode) -> Result<HashSet<String>> {
    let mut paths = HashSet::new();
    if let Mode::Changes { base } = mode {
        if let Some(rev) = base
            && !verify_ref(root, rev)
        {
            bail!("Base ref {rev} was not found. Fetch the branch or use an existing commit.");
        }
        let rev = base.as_deref().unwrap_or("HEAD");
        if !rev.starts_with('-') {
            let args = [
                "diff",
                "--no-color",
                "--relative",
                "--name-only",
                "-z",
                "--diff-filter=ACMR",
                rev,
                "--",
            ];
            paths.extend(git_list(root, &args).unwrap_or_default());
        }
        if base.is_none() && !verify_ref(root, rev) {
            paths.extend(staged(root));
        }
        paths.extend(untracked(root));
    } else if *mode == Mode::Staged {
        paths.extend(staged(root));
    }
    Ok(paths)
}

fn staged(root: &Path) -> Vec<String> {
    git_list(
        root,
        &[
            "diff",
            "--no-color",
            "--relative",
            "--cached",
            "--name-only",
            "-z",
            "--diff-filter=ACMR",
        ],
    )
    .unwrap_or_default()
}

fn untracked(root: &Path) -> Vec<String> {
    git_list(root, &["ls-files", "-z", "--others", "--exclude-standard"]).unwrap_or_default()
}

#[derive(Debug)]
pub enum Changed {
    All,
    Hunks(Vec<RangeInclusive<usize>>),
}

pub fn changed_lines(root: &Path, mode: &Mode) -> BTreeMap<String, Changed> {
    const DIFF: &[&str] = &[
        "-c",
        "core.quotePath=false",
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--relative",
        "-U0",
        "--diff-filter=ACMR",
    ];
    let mut args = DIFF.to_vec();
    let mut new_paths = Vec::new();
    match mode {
        Mode::Full => return BTreeMap::new(),
        Mode::Staged => args.push("--cached"),
        Mode::Changes { base } => {
            let rev = base.as_deref().unwrap_or("HEAD");
            if rev.starts_with('-') {
                return BTreeMap::new();
            }
            args.push(rev);
            new_paths = untracked(root);
            if base.is_none() && !verify_ref(root, rev) {
                new_paths.extend(staged(root));
            }
        }
    }
    args.push("--");
    let mut changed = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map_or_else(BTreeMap::new, |output| {
            parse_hunks(&String::from_utf8_lossy(&output.stdout))
        });
    changed.extend(new_paths.into_iter().map(|name| (name, Changed::All)));
    changed
}

fn parse_hunks(diff: &str) -> BTreeMap<String, Changed> {
    let mut files = BTreeMap::new();
    let mut current = None;
    let mut body = false;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            body = false;
            current = None;
        }
        if !body {
            let name = line
                .strip_prefix("+++ b/")
                .or_else(|| line.strip_prefix("rename to "));
            if let Some(name) = name {
                let name = name.trim_end_matches('\t').to_owned();
                files
                    .entry(name.clone())
                    .or_insert_with(|| Changed::Hunks(Vec::new()));
                current = Some(name);
            }
        }
        let Some(captures) = HUNK.captures(line) else {
            continue;
        };
        body = true;
        let start = captures[1].parse::<usize>().unwrap_or(0);
        let count = captures
            .get(2)
            .and_then(|number| number.as_str().parse::<usize>().ok())
            .unwrap_or(1);
        if count > 0
            && let Some(Changed::Hunks(ranges)) =
                current.as_ref().and_then(|name| files.get_mut(name))
        {
            ranges.push(start..=start.saturating_add(count - 1));
        }
    }
    files
}

const HEAVY_DIRECTORIES: &[&str] = &["node_modules", ".git", ".pnpm-store", ".yarn"];

pub const EXCLUSION_REASONS: &[(&str, &str)] = &[
    ("builtin-directory", "Built-in directory policy"),
    ("generated", "Generated files"),
    ("gitignore", ".gitignore"),
    (
        "statixignore",
        ".statixignore / .slopdetectorignore / .aislopignore",
    ),
    ("user-exclude", "User exclude"),
    ("include-filter", "Include filtering"),
];

pub fn explain(root: &Path, config: &Config, scope: &Scope, mode: &Mode) -> serde_json::Value {
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    let (ignore, excludes) = ignore_matchers(root, &config.exclude);
    let include = matcher(&config.include, false);
    let declared = scope
        .project_files
        .iter()
        .filter(|file| file.path.ends_with(".d.ts"))
        .map(|file| file.path.as_str())
        .collect::<BTreeSet<_>>();
    let unsupported = scope
        .project_candidates
        .iter()
        .filter(|path| {
            matches!(
                role(path, &include, &ignore, &excludes),
                Role::Unsupported(_)
            )
        })
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let selected = scope
        .files
        .iter()
        .chain(&scope.test_files)
        .map(|file| file.path.as_str())
        .chain(declared.iter().copied())
        .chain(unsupported.iter().copied())
        .collect::<HashSet<_>>();
    let ignored = git_list(
        root,
        &[
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
        ],
    )
    .unwrap_or_default()
    .into_iter()
    .collect::<HashSet<_>>();
    let skipped = Arc::new(Mutex::new(Vec::new()));
    let mut paths = if *mode == Mode::Full {
        let skipped_for_walker = Arc::clone(&skipped);
        let root_for_walker = root.to_path_buf();
        WalkBuilder::new(root)
            .standard_filters(false)
            .follow_links(false)
            .filter_entry(move |entry| {
                let skip = entry.depth() != 0
                    && entry.file_type().is_some_and(|kind| kind.is_dir())
                    && HEAVY_DIRECTORIES.contains(
                        &entry
                            .file_name()
                            .to_string_lossy()
                            .to_ascii_lowercase()
                            .as_str(),
                    );
                if skip
                    && let Ok(path) = entry.path().strip_prefix(&root_for_walker)
                    && let Ok(mut paths) = skipped_for_walker.lock()
                {
                    paths.push(normalized_path(path));
                }
                !skip
            })
            .build()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_some_and(|t| t.is_file()))
            .filter_map(|entry| entry.path().strip_prefix(root).ok().map(normalized_path))
            .collect::<Vec<_>>()
    } else {
        scoped_paths(root, mode)
            .unwrap_or_default()
            .into_iter()
            .collect()
    };
    paths.sort_unstable();
    paths.dedup();
    let mut skipped = skipped
        .lock()
        .map_or_else(|_| Vec::new(), |mut paths| std::mem::take(&mut *paths));
    skipped.sort_unstable();
    skipped.dedup();
    let mut groups = BTreeMap::<&str, Vec<String>>::new();
    for path in paths
        .into_iter()
        .filter(|path| !selected.contains(path.as_str()))
    {
        let status = role(&path, &include, &ignore, &excludes);
        let excluded = match status {
            Role::Excluded(reason @ ("builtin-directory" | "generated")) => Some(reason),
            _ if ignored.contains(&path) => Some("gitignore"),
            Role::Excluded(reason) if reason != "extension" => Some(reason),
            _ => None,
        };
        if let Some(reason) = excluded {
            groups.entry(reason).or_default().push(path);
        }
    }
    let exclusions = EXCLUSION_REASONS
        .iter()
        .map(|(reason, label)| {
            let files = groups.get(reason).map(Vec::as_slice).unwrap_or_default();
            json!({"count":files.len(),"examples":files.iter().take(5).collect::<Vec<_>>(),
               "label":label,"reason":reason,"truncated":files.len() > 5})
        })
        .collect::<Vec<_>>();
    let project_root =
        if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
            root.strip_prefix(home).map_or_else(
                |_| normalized_path(root),
                |path| {
                    if path.as_os_str().is_empty() {
                        "~".to_owned()
                    } else {
                        format!("~/{}", normalized_path(path))
                    }
                },
            )
        } else {
            normalized_path(root)
        };
    json!({
        "schemaVersion": "1", "projectRoot":project_root, "scanMode": mode.label(),
        "baseRef": matches!(mode, Mode::Changes { .. }).then(|| mode.base().unwrap_or("HEAD")),
        "languages": scope.languages(),
        "counts": {"production": scope.files.len(), "test": scope.test_files.len(),
                   "declaration": scope.declaration_count, "unsupported": unsupported.len(),
                   "excluded": groups.values().map(Vec::len).sum::<usize>()},
        "samples": {"production": scope.files.iter().take(5).map(|f| f.path.as_str()).collect::<Vec<_>>(),
                    "test": scope.test_files.iter().take(5).map(|f| f.path.as_str()).collect::<Vec<_>>(),
                    "declaration":declared.into_iter().take(5).collect::<Vec<_>>(),
                    "unsupported": unsupported.into_iter().take(5).collect::<Vec<_>>()},
        "exclusions": exclusions,
        "skippedDirectories":{"count": skipped.len(),"examples": skipped.iter().take(5).collect::<Vec<_>>(),"truncated":skipped.len()>5}
    })
}

pub fn frameworks(root: &Path) -> Vec<&'static str> {
    let manifest = fs::read(root.join("package.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
    let mut found = Vec::new();
    if let Some(manifest) = manifest {
        found.extend(
            [
                ("next", "nextjs"),
                ("react", "react"),
                ("vite", "vite"),
                ("@remix-run/react", "remix"),
                ("expo", "expo"),
                ("astro", "astro"),
            ]
            .into_iter()
            .filter_map(|(name, framework)| {
                ["dependencies", "devDependencies"]
                    .iter()
                    .any(|group| {
                        manifest[*group][name]
                            .as_str()
                            .is_some_and(|value| !value.is_empty())
                    })
                    .then_some(framework)
            }),
        );
    }
    for (prefix, name) in [("next", "nextjs"), ("astro", "astro")] {
        if !found.contains(&name)
            && ["js", "mjs", "ts", "cjs"]
                .iter()
                .any(|ext| root.join(format!("{prefix}.config.{ext}")).is_file())
        {
            found.push(name);
        }
    }
    if let Ok(requirements) = fs::read_to_string(root.join("requirements.txt")) {
        let dependencies = requirements.to_ascii_lowercase();
        found.extend(
            ["django", "flask", "fastapi"]
                .into_iter()
                .filter(|name| dependencies.contains(name)),
        );
    }
    if found.is_empty() {
        found.push("none");
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_only_selected_roles_and_withholds_unsampled_languages() -> Result<()> {
        let root = tempfile::tempdir()?;
        fs::create_dir(root.path().join("tests"))?;
        fs::create_dir(root.path().join("vendor"))?;
        fs::write(root.path().join("app.py"), "")?;
        fs::write(root.path().join("types.d.ts"), "")?;
        fs::write(root.path().join("tests/test_app.py"), "")?;
        fs::write(root.path().join("tests/helper.py"), "")?;
        fs::write(root.path().join("vendor/client.py"), "")?;
        for i in 0..10 {
            fs::write(root.path().join(format!("widget{i}.kt")), "")?;
        }
        let result = collect(
            &root.path().canonicalize()?,
            &Config::default(),
            &Mode::Full,
        )?;
        assert_eq!(
            (
                result.files.len(),
                result.test_files.len(),
                result.project_files.len()
            ),
            (2, 1, 2)
        );
        assert_eq!(result.coverage.supported_files, 3);
        assert_eq!(result.coverage.unsupported_files, 10);
        assert!(!result.coverage.scoreable);
        Ok(())
    }

    #[test]
    fn parses_hunks_without_treating_their_contents_as_headers() {
        let h = parse_hunks("diff --git a/a b/a\n+++ b/a\n@@ -1,0 +2,2 @@\n+++ b/wrong\n+more");
        assert_eq!(h.len(), 1);
        assert!(matches!(h.get("a"), Some(Changed::Hunks(h)) if h.len() == 1 && h[0] == (2..=3)));
    }
}
