use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Component, Path, PathBuf};

use globset::{GlobBuilder, GlobMatcher};
use toml::Value;

use super::{
    collect_python_toml, dependency_name, js_resolution::resolve, normalize_python, read_owned,
    requirements_name,
};

const SKIP: &[&str] = &[
    ".git",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    ".tox",
    ".venv",
    "__pycache__",
    "build",
    "dist",
    "node_modules",
    "site-packages",
];
const MAX_MANIFEST_DEPTH: usize = 4;
const MAX_REQUIREMENTS_FILES: usize = 64;
const MAX_WORKSPACE_DIRECTORIES: usize = 10_000;
const MAX_WORKSPACE_DIRECTORY_ENTRIES: usize = 5_000;
const MAX_WORKSPACE_DEPTH: usize = 32;
const MAX_WORKSPACE_MATCH_STEPS: usize = 200_000;
const MAX_WORKSPACE_PATTERN_BYTES: usize = 4096;
const MAX_WORKSPACE_PATTERNS: usize = 128;

#[derive(Default)]
pub(super) struct Resolver {
    root: PathBuf,
    scopes: BTreeMap<PathBuf, Scope>,
    workspace: Option<Workspace>,
    ancestor_scope: Option<PathBuf>,
    fallback: BTreeSet<String>,
}

#[derive(Default)]
struct Scope {
    active: bool,
    packages: BTreeSet<String>,
}

struct Workspace {
    directory: PathBuf,
    members: BTreeSet<PathBuf>,
    excluded: BTreeSet<PathBuf>,
    shared: BTreeSet<String>,
}

impl Resolver {
    pub fn load(root: &Path) -> Self {
        let mut scopes = BTreeMap::new();
        add_scopes(root, 0, &mut scopes);
        let workspace = ancestor_workspace(root);
        let ancestor_scope = if let Some(workspace) = workspace.as_ref() {
            root.ancestors()
                .take_while(|dir| dir.starts_with(&workspace.directory))
                .find(|dir| has_manifest(dir))
                .map(Path::to_owned)
        } else {
            None
        };
        if let Some(directory) = ancestor_scope.as_ref() {
            scopes
                .entry(directory.clone())
                .or_insert_with(|| read_scope(directory));
        }
        let workspace = workspace.filter(|workspace| {
            ancestor_scope.as_deref().is_none_or(|directory| {
                directory == workspace.directory || workspace.members.contains(directory)
            })
        });
        if let Some(workspace) = workspace.as_ref() {
            for directory in workspace.members.iter().chain(&workspace.excluded) {
                if directory.starts_with(root) {
                    scopes
                        .entry(directory.clone())
                        .or_insert_with(|| read_scope(directory));
                }
            }
        }
        let fallback = scopes
            .iter()
            .filter(|(dir, _)| {
                dir.strip_prefix(root).ok().is_some_and(|path| {
                    !path
                        .components()
                        .any(|component| component.as_os_str().to_string_lossy().starts_with('.'))
                })
            })
            .flat_map(|(_, scope)| scope.packages.iter().cloned())
            .collect();
        Self {
            root: root.into(),
            scopes,
            workspace,
            ancestor_scope,
            fallback,
        }
    }

    pub fn packages(&self, path: &Path) -> Option<(BTreeSet<String>, &Path)> {
        let absolute = self.root.join(path);
        let parent = absolute.parent()?;
        let root_scope = self.scopes.get(&self.root);
        let nested = parent
            .ancestors()
            .take_while(|ancestor| ancestor.starts_with(&self.root))
            .filter(|ancestor| *ancestor != self.root)
            .find_map(|ancestor| {
                self.scopes
                    .get_key_value(ancestor)
                    .filter(|(_, scope)| scope.active)
            });
        let in_workspace = self.workspace.as_ref().is_some_and(|workspace| {
            let nearest = parent
                .ancestors()
                .take_while(|dir| dir.starts_with(&workspace.directory))
                .find(|dir| has_manifest(dir));
            nearest.is_some_and(|dir| dir == workspace.directory || workspace.members.contains(dir))
        });
        let mut packages = BTreeSet::new();
        let mut active = false;
        if let Some(root_scope) = root_scope.filter(|scope| scope.active) {
            active = true;
            if self.workspace.is_none() || in_workspace {
                packages.extend(root_scope.packages.iter().cloned());
            }
        }
        let mut import_root = self.root.as_path();
        if let Some((directory, scope)) = nested {
            active = true;
            import_root = directory;
            packages.extend(scope.packages.iter().cloned());
        } else if let Some(dir) = self.ancestor_scope.as_ref()
            && let Some(scope) = self.scopes.get(dir).filter(|scope| scope.active)
        {
            active = true;
            import_root = dir;
            packages.extend(scope.packages.iter().cloned());
        }
        if in_workspace && let Some(workspace) = self.workspace.as_ref() {
            active = true;
            packages.extend(workspace.shared.iter().cloned());
        }
        if packages.is_empty() && active && self.workspace.is_none() {
            packages.extend(self.fallback.iter().cloned());
        }
        active.then_some((packages, import_root))
    }
}

fn add_scopes(directory: &Path, depth: usize, scopes: &mut BTreeMap<PathBuf, Scope>) {
    if depth > MAX_MANIFEST_DEPTH {
        return;
    }
    if depth == 0 || has_manifest(directory) {
        let scope = read_scope(directory);
        if depth == 0 || scope.active {
            scopes.insert(directory.into(), scope);
        }
    }
    if depth == MAX_MANIFEST_DEPTH {
        return;
    }
    if let Ok(entries) = std::fs::read_dir(directory) {
        for entry in entries.filter_map(Result::ok) {
            if entry.file_type().is_ok_and(|kind| kind.is_dir())
                && !SKIP.contains(&entry.file_name().to_string_lossy().as_ref())
            {
                add_scopes(&entry.path(), depth + 1, scopes);
            }
        }
    }
}

fn has_manifest(directory: &Path) -> bool {
    ["pyproject.toml", "Pipfile"].iter().any(|file| {
        directory
            .join(file)
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_file() || metadata.is_symlink())
    }) || !requirement_seeds(directory).is_empty()
}

fn requirement_seeds(directory: &Path) -> Vec<PathBuf> {
    let candidate = |entry: std::fs::DirEntry, require_name: bool| {
        let filename = entry.file_name();
        let name = filename.to_string_lossy();
        if name.to_ascii_lowercase().contains("constraint") {
            return None;
        }
        let matches = if require_name {
            requirements_name(&name)
        } else {
            re!(r"(?i)\.(?:txt|in)$").is_match(&name)
        };
        let regular = entry
            .file_type()
            .is_ok_and(|metadata| metadata.is_file() || metadata.is_symlink());
        (matches && regular).then(|| entry.path())
    };
    let mut seeds: Vec<_> = std::fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| candidate(entry, true))
        .collect();
    let nested = directory.join("requirements");
    if nested
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_dir())
    {
        seeds.extend(
            std::fs::read_dir(nested)
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .filter_map(|entry| candidate(entry, false)),
        );
    }
    seeds.sort();
    seeds
}

fn read_requirements(directory: &Path, packages: &mut BTreeSet<String>) -> bool {
    let mut queue: VecDeque<_> = requirement_seeds(directory).into();
    let mut visited = BTreeSet::new();
    let mut constraints = BTreeSet::new();
    let mut files = BTreeMap::new();
    let include = re!(r"^(?:-r|--requirement)(?:\s+|=)(\S+)");
    let constrain = re!(r"^(?:-c|--constraint)(?:\s+|=)(\S+)");
    while let Some(file) = queue.pop_front() {
        if visited.len() == MAX_REQUIREMENTS_FILES {
            break;
        }
        if !visited.insert(file.clone()) {
            continue;
        }
        let Some(contents) = read_owned(directory, &file) else {
            continue;
        };
        let Some(from_directory) = file.parent() else {
            continue;
        };
        for line in contents.lines().map(str::trim) {
            if let Some(captures) = include.captures(line)
                && let Some(path) = resolve(directory, from_directory, &captures[1])
            {
                queue.push_back(path);
            } else if let Some(captures) = constrain.captures(line)
                && let Some(path) = resolve(directory, from_directory, &captures[1])
            {
                constraints.insert(path);
            }
        }
        files.insert(file, contents);
    }
    for (file, contents) in &files {
        if !constraints.contains(file) {
            packages.extend(contents.lines().filter_map(dependency_name));
        }
    }
    !files.is_empty()
}

fn read_scope(directory: &Path) -> Scope {
    let mut scope = Scope::default();
    scope.active |= read_requirements(directory, &mut scope.packages);
    for file in ["pyproject.toml", "Pipfile"] {
        if let Some(text) = read_owned(directory, Path::new(file)) {
            scope.active = true;
            if let Ok(document) = toml::from_str::<Value>(&text) {
                collect_python_toml(&document, &mut scope.packages);
            }
        }
    }
    for subdir in ["", "src", "lib"] {
        let root = directory.join(subdir);
        if !root
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_dir())
        {
            continue;
        }
        for entry in std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_ok_and(|ty| ty.is_dir()) {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || SKIP.contains(&name.as_ref()) {
                continue;
            }
            if entry
                .path()
                .join("__init__.py")
                .symlink_metadata()
                .is_ok_and(|metadata| metadata.is_file())
            {
                scope.packages.insert(normalize_python(&name));
            }
        }
    }
    scope
}

fn ancestor_workspace(root: &Path) -> Option<Workspace> {
    for directory in root.ancestors().take(32) {
        let file = directory.join("pyproject.toml");
        if !file.exists() {
            continue;
        }
        let text = read_owned(directory, Path::new("pyproject.toml"))?;
        let doc = toml::from_str::<Value>(&text).ok()?;
        let tool = if let Some(tool) = doc.get("tool") {
            Some(tool.as_table()?)
        } else {
            None
        };
        let uv = tool.and_then(|table| table.get("uv"));
        let Some(uv) = uv else {
            continue;
        };
        let uv = uv.as_table()?;
        if uv
            .get("managed")
            .is_some_and(|managed| managed.as_bool() != Some(true))
        {
            return None;
        }
        let Some(workspace) = uv.get("workspace") else {
            continue;
        };
        let root_name = match doc.get("project") {
            Some(project) => Some(project_name(project)?),
            None => None,
        };
        let workspace = workspace.as_table()?;
        let mut matcher =
            WorkspaceMatcher::new(workspace.get("members"), workspace.get("exclude"))?;
        return matcher.expand(directory, root_name);
    }
    None
}

fn project_name(project: &Value) -> Option<String> {
    let name = project.get("name")?.as_str()?;
    if !re!(r"^[A-Za-z0-9](?:[A-Za-z0-9._-]*[A-Za-z0-9])?$").is_match(name) {
        return None;
    }
    let dynamic = string_array(project.get("dynamic"))?;
    if let Some(version) = project.get("version") {
        let version = version.as_str()?;
        if !re!(r"(?i)^\s*v?(?:\d+!)?\d+(?:\.\d+)*(?:[-_.]?(?:alpha|a|beta|b|preview|pre|c|rc)[-_.]?\d*)?(?:-\d+|[-_.]?(?:post|rev|r)[-_.]?\d*)?(?:[-_.]?dev[-_.]?\d*)?(?:\+[A-Za-z0-9]+(?:[-_.][A-Za-z0-9]+)*)?\s*$").is_match(version)
        {
            return None;
        }
    } else if !dynamic.contains(&"version") {
        return None;
    }
    string_array(project.get("dependencies"))?;
    if let Some(extras) = project.get("optional-dependencies") {
        let mut names = BTreeSet::new();
        for (name, deps) in extras.as_table()? {
            if !re!(r"^[A-Za-z0-9](?:[A-Za-z0-9._-]*[A-Za-z0-9])?$").is_match(name)
                || !names.insert(project_id(name))
                || string_array(Some(deps)).is_none()
            {
                return None;
            }
        }
    }
    Some(project_id(name))
}

fn project_id(name: &str) -> String {
    re!(r"[-_.]+")
        .replace_all(&name.to_ascii_lowercase(), "-")
        .into_owned()
}

fn string_array(value: Option<&Value>) -> Option<Vec<&str>> {
    match value {
        Some(value) => value.as_array()?.iter().map(Value::as_str).collect(),
        None => Some(Vec::new()),
    }
}

enum Admission {
    Managed(String),
    Unmanaged,
    Missing,
}

fn member_admission(directory: &Path) -> Option<Admission> {
    if !directory.join("pyproject.toml").exists() {
        return Some(Admission::Missing);
    }
    let text = read_owned(directory, Path::new("pyproject.toml"))?;
    let doc = toml::from_str::<Value>(&text).ok()?;
    if let Some(tool) = doc.get("tool")
        && let Some(uv) = tool.as_table()?.get("uv")
    {
        let uv = uv.as_table()?;
        if let Some(managed) = uv.get("managed")
            && !managed.as_bool()?
        {
            return Some(Admission::Unmanaged);
        }
        if uv.contains_key("workspace") {
            return None;
        }
    }
    project_name(doc.get("project")?).map(Admission::Managed)
}

fn normalize_pattern(pattern: &str) -> Option<String> {
    #[cfg(windows)]
    let pattern = pattern.replace('\\', "/");
    let path = Path::new(&pattern);
    if path.is_absolute() || pattern.len() > MAX_WORKSPACE_PATTERN_BYTES {
        return None;
    }
    let mut segments = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                segments.pop()?;
            }
            Component::Normal(segment) => segments.push(segment.to_str()?),
            _ => return None,
        }
    }
    Some(segments.join("/"))
}

struct MemberPattern {
    parts: Vec<PatternPart>,
}

enum PatternPart {
    Recursive,
    Literal(String),
    Matcher(GlobMatcher),
}

impl MemberPattern {
    fn new(raw: &str) -> Option<Self> {
        let normalized = normalize_pattern(raw)?;
        let mut parts = Vec::new();
        for part in normalized.split('/').filter(|part| !part.is_empty()) {
            if part == "**" {
                parts.push(PatternPart::Recursive);
            } else if part.contains("**") {
                return None;
            } else if part.contains(['[', ']', '?', '*']) {
                let pattern = GlobBuilder::new(part)
                    .literal_separator(true)
                    .backslash_escape(false)
                    .build()
                    .ok()?;
                parts.push(PatternPart::Matcher(pattern.compile_matcher()));
            } else {
                parts.push(PatternPart::Literal(part.into()));
            }
        }
        Some(Self { parts })
    }

    fn participation(&self, segments: &[&str], budget: &mut usize) -> Option<(bool, bool)> {
        let mut indices = BTreeSet::from([0]);
        for &segment in segments {
            self.expand_empty_segments(&mut indices);
            let mut next = BTreeSet::new();
            for index in indices {
                *budget = budget.checked_sub(1)?;
                match self.parts.get(index) {
                    Some(PatternPart::Recursive) => {
                        next.insert(index);
                    }
                    Some(PatternPart::Literal(s)) if s == segment => {
                        next.insert(index + 1);
                    }
                    Some(PatternPart::Matcher(glob)) if glob.is_match(segment) => {
                        next.insert(index + 1);
                    }
                    _ => {}
                }
            }
            indices = next;
            if indices.is_empty() {
                return Some((false, false));
            }
        }
        self.expand_empty_segments(&mut indices);
        Some((
            indices.contains(&self.parts.len()),
            indices.iter().any(|&index| index < self.parts.len()),
        ))
    }

    fn expand_empty_segments(&self, indices: &mut BTreeSet<usize>) {
        let Some(&first) = indices.first() else {
            return;
        };
        for (index, part) in self.parts.iter().enumerate().skip(first) {
            if indices.contains(&index) && matches!(part, PatternPart::Recursive) {
                indices.insert(index + 1);
            }
        }
    }
}

struct WorkspaceMatcher {
    members: Vec<MemberPattern>,
    excludes: Vec<GlobMatcher>,
    budget: usize,
}

impl WorkspaceMatcher {
    fn new(members: Option<&Value>, exclude: Option<&Value>) -> Option<Self> {
        let members = string_array(members)?;
        let exclude = string_array(exclude)?;
        if members.len() + exclude.len() > MAX_WORKSPACE_PATTERNS {
            return None;
        }
        let members = members
            .into_iter()
            .map(MemberPattern::new)
            .collect::<Option<_>>()?;
        let excludes = exclude
            .into_iter()
            .map(|pattern| {
                let normalized = normalize_pattern(pattern)?;
                GlobBuilder::new(&normalized)
                    .literal_separator(false)
                    .backslash_escape(false)
                    .build()
                    .ok()
                    .map(|g| g.compile_matcher())
            })
            .collect::<Option<_>>()?;
        Some(Self {
            members,
            excludes,
            budget: MAX_WORKSPACE_MATCH_STEPS,
        })
    }

    fn participates(&mut self, root: &Path, directory: &Path) -> Option<(bool, bool)> {
        let local = directory.strip_prefix(root).ok()?;
        let components: Vec<_> = local
            .components()
            .map(|part| part.as_os_str().to_str())
            .collect::<Option<_>>()?;
        let mut result = (false, false);
        for pattern in &self.members {
            let (matches, descends) = pattern.participation(&components, &mut self.budget)?;
            result = (result.0 || matches, result.1 || descends);
        }
        Some(result)
    }

    fn excluded(&mut self, path: &Path) -> Option<bool> {
        self.budget = self.budget.checked_sub(self.excludes.len())?;
        Some(self.excludes.iter().any(|pattern| pattern.is_match(path)))
    }

    fn expand(&mut self, root: &Path, root_name: Option<String>) -> Option<Workspace> {
        let mut shared = read_scope(root).packages;
        let mut workspace = Workspace {
            directory: root.into(),
            members: BTreeSet::new(),
            excluded: BTreeSet::new(),
            shared: BTreeSet::new(),
        };
        let root_has_metadata = root_name.is_some();
        let mut seen_names: BTreeSet<_> = root_name.into_iter().collect();
        let mut pending = vec![(root.to_owned(), 0)];
        let mut visited = 0;
        while let Some((directory, depth)) = pending.pop() {
            visited += 1;
            if visited > MAX_WORKSPACE_DIRECTORIES {
                return None;
            }
            let (matches, descend) = self.participates(root, &directory)?;
            if matches {
                let rel = directory.strip_prefix(root).ok()?;
                if self.excluded(rel)? {
                    workspace.excluded.insert(directory.clone());
                } else if directory == root {
                    if !root_has_metadata {
                        return None;
                    }
                } else {
                    match member_admission(&directory)? {
                        Admission::Unmanaged => {
                            workspace.excluded.insert(directory.clone());
                        }
                        Admission::Managed(name) => {
                            if !seen_names.insert(name) {
                                return None;
                            }
                            shared.extend(read_scope(&directory).packages);
                            workspace.members.insert(directory.clone());
                        }
                        Admission::Missing => {
                            if !directory.file_name()?.to_str()?.starts_with('.') {
                                return None;
                            }
                        }
                    }
                }
            }
            if !descend {
                continue;
            }
            for (index, entry) in std::fs::read_dir(&directory).ok()?.enumerate() {
                if index >= MAX_WORKSPACE_DIRECTORY_ENTRIES {
                    return None;
                }
                let entry = entry.ok()?;
                let child = entry.path();
                let kind = entry.file_type().ok()?;
                if !kind.is_symlink() && !kind.is_dir() {
                    continue;
                }
                let (matches, descendant) = self.participates(root, &child)?;
                if !(matches || descendant) {
                    continue;
                }
                if kind.is_symlink() {
                    if self.excluded(child.strip_prefix(root).ok()?)? {
                        continue;
                    }
                    if child.metadata().ok()?.is_dir() {
                        return None;
                    }
                    continue;
                }
                if depth >= MAX_WORKSPACE_DEPTH
                    || (descendant && SKIP.contains(&entry.file_name().to_string_lossy().as_ref()))
                {
                    return None;
                }
                pending.push((child, depth + 1));
            }
        }
        workspace.shared = shared;
        Some(workspace)
    }
}

#[cfg(test)]
mod tests {
    use super::{Path, Resolver};

    fn write(root: &Path, file: &str, body: &str) {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("directory");
        std::fs::write(path, body).expect("fixture");
    }

    fn pyproject(root: &Path, directory: &str, name: &str, dependencies: &str, extras: &str) {
        let prefix = if directory.is_empty() {
            String::new()
        } else {
            format!("{directory}/")
        };
        write(
            root,
            &format!("{prefix}pyproject.toml"),
            &format!(
                "[project]\nname='{name}'\nversion='1.0'\ndependencies=[{dependencies}]\n{extras}\n"
            ),
        );
    }

    fn packages(root: &Path, file: &str) -> Vec<String> {
        Resolver::load(root)
            .packages(Path::new(file))
            .expect("Python project")
            .0
            .into_iter()
            .collect()
    }

    #[test]
    fn shares_uv_sibling_deps_between_only_admitted_members() {
        let root = tempfile::tempdir().expect("workspace");
        let project = root.path();
        pyproject(
            project,
            "",
            "collection",
            "'root-dep'",
            "[tool.uv.workspace]\nmembers=['packages/./*', 'applications/../packages/*']\nexclude=['packages/ignored']",
        );
        pyproject(project, "packages/first", "first", "'first-dep'", "");
        pyproject(project, "packages/second", "second", "'second-dep'", "");
        pyproject(project, "packages/ignored", "ignored", "'ignored-dep'", "");
        pyproject(
            project,
            "packages/unmanaged",
            "unmanaged",
            "'private-dep'",
            "[tool.'uv']\nmanaged=false",
        );
        pyproject(
            project,
            "packages/second/subproject",
            "unrelated",
            "'isolated-dep'",
            "",
        );
        write(project, "packages/first/src/local_pkg/__init__.py", "");
        let accumulated = packages(project, "packages/second/module.py");
        assert_eq!(
            accumulated,
            [
                "collection",
                "first",
                "first-dep",
                "local-pkg",
                "root-dep",
                "second",
                "second-dep"
            ]
        );
        let ignored = packages(project, "packages/ignored/module.py");
        assert_eq!(ignored, ["ignored", "ignored-dep"]);
        let unmanaged = packages(project, "packages/unmanaged/module.py");
        assert_eq!(unmanaged, ["private-dep", "unmanaged"]);
        let isolated = packages(project, "packages/second/subproject/module.py");
        assert_eq!(isolated, ["isolated-dep", "unrelated"]);
        let scanned_subdirectory = packages(&project.join("packages/first/src"), "main.py");
        assert_eq!(scanned_subdirectory, accumulated);
    }

    #[test]
    fn constraints_do_not_mask_imports_and_recursive_requirements_remain_bounded() {
        let root = tempfile::tempdir().expect("workspace");
        let external = tempfile::tempdir().expect("external workspace");
        let root = root.path();
        write(
            root,
            "requirements/base.txt",
            "root-dep==1\n-r ../production.in\n--constraint=locked.txt\n",
        );
        write(root, "requirements/locked.txt", "pin-only==1\n");
        write(
            root,
            "production.in",
            &format!(
                "included_dep>=2\n-r requirements/base.txt\n-r {}/external.txt\n",
                external.path().display()
            ),
        );
        write(external.path(), "external.txt", "external-dep\n");
        assert_eq!(packages(root, "main.py"), ["included-dep", "root-dep"]);
    }

    #[test]
    fn invalid_or_duplicate_workspace_members_do_not_leak_deps() {
        let project = tempfile::tempdir().expect("workspace");
        let root = project.path();
        pyproject(
            root,
            "",
            "root",
            "'root-dep'",
            "[tool.uv.workspace]\nmembers=['packages/*']",
        );
        pyproject(root, "packages/first", "duplicate_name", "'first-dep'", "");
        pyproject(
            root,
            "packages/second",
            "duplicate-name",
            "'second-dep'",
            "",
        );
        assert_eq!(packages(root, "main.py"), ["root", "root-dep"]);
        write(
            root,
            "packages/second/pyproject.toml",
            "[project]\nname='second'\ndependencies=['second-dep']\n",
        );
        assert_eq!(packages(root, "main.py"), ["root", "root-dep"]);
    }

    #[cfg(unix)]
    #[test]
    fn unsafe_member_links_fail_closed_and_excluded_links_are_ignored() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().expect("workspace");
        let external = tempfile::tempdir().expect("external workspace");
        let root = root.path();
        pyproject(
            root,
            "",
            "root",
            "'root-dep'",
            "[tool.uv.workspace]\nmembers=['packages/**/*']",
        );
        pyproject(root, "packages/member", "member", "'member-dep'", "");
        pyproject(external.path(), "", "outside", "'outside-dep'", "");
        symlink(external.path(), root.join("packages/outside")).expect("external symlink");
        assert_eq!(packages(root, "main.py"), ["root", "root-dep"]);
        pyproject(
            root,
            "",
            "root",
            "'root-dep'",
            "[tool.uv.workspace]\nmembers=['packages/**/*']\nexclude=['packages/*outside']",
        );
        assert_eq!(
            packages(root, "main.py"),
            ["member", "member-dep", "root", "root-dep"]
        );
    }
}
