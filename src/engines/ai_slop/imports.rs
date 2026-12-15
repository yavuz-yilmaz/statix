use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::engines::Context;
use crate::model::{Diagnostic, Language, Severity, SourceFile};

use super::{contains_name, finding, indent, is_js, is_non_production, lex::Source};

mod data;
mod js_resolution;
mod python_resolution;
mod references;

use references::References;

pub(super) fn check_file(
    context: &Context<'_>,
    manifest: &ImportEnvironment,
    source: &Source<'_>,
    out: &mut Vec<Diagnostic>,
) {
    let file = source.file;
    if is_js(file.language) {
        duplicate_imports(source, out);
        if manifest.has_js && !is_non_production(&file.path) {
            detect_js_imports(context, manifest, source, out);
        }
    } else if file.language == Language::Python {
        if !is_non_production(&file.path) {
            detect_python_imports(context, manifest, source, out);
        }
    } else {
        return;
    }
    unused_imports(context, source, out);
}

pub(super) fn check_project(context: &Context<'_>, out: &mut Vec<Diagnostic>) {
    duplicate_requirements(context, out);
    unused_css(context, out);
}

fn duplicate_imports(source: &Source<'_>, out: &mut Vec<Diagnostic>) {
    let mut buckets = BTreeMap::new();
    for (i, line) in source.code().split('\n').enumerate() {
        if !line.trim_start().starts_with("import") {
            continue;
        }
        let Some(m) = re!(r#"^\s*import\s+([^;]*?)\s+from\s+["']([^"']+)["']"#).captures(line)
        else {
            continue;
        };
        let clause = &m[1];
        let spec = m.get(2).expect("specifier").as_str();
        let kind = if re!(r"\*\s+as\s+").is_match(clause) {
            "namespace"
        } else if re!(r"^\s*type\b").is_match(clause)
            || re!(r"\{([^}]*)\}").captures(clause).is_some_and(|members| {
                let nonempty: Vec<_> = members[1]
                    .split(',')
                    .map(str::trim)
                    .filter(|m| !m.is_empty())
                    .collect();
                !nonempty.is_empty() && nonempty.iter().all(|member| member.starts_with("type "))
            })
        {
            "type"
        } else {
            "value"
        };
        let first = *buckets.entry((spec, kind)).or_insert(i + 1);
        if first != i + 1 {
            out.push(finding(source.file, "duplicate-import", Severity::Warning, i + 1, 1,
                format!("\"{spec}\" is also imported on line {first}. Merge into a single import statement."),
                "Two imports from the same module split readers' attention and grow the import block. Run slopdetector fix to merge them automatically.", true));
        }
    }
}

fn unused_imports(context: &Context<'_>, source: &Source<'_>, out: &mut Vec<Diagnostic>) {
    if !source.raw().contains("import") {
        return;
    }
    let raw: Vec<_> = source.raw().split('\n').collect();
    let mut excluded = BTreeSet::new();
    let mut symbols = Vec::new();
    let python = source.file.language == Language::Python;
    let mut i = 0;
    while i < raw.len() {
        let line = raw[i].trim();
        if python {
            if !line.starts_with("from") && !line.starts_with("import") {
                i += 1;
                continue;
            }
            if let Some(m) = re!(r"^from\s+([\w.]+)\s+import\s+(.+)").captures(line) {
                excluded.insert(i);
                if &m[1] != "__future__" && m[2].trim() != "*" {
                    let cleaned = m[2].split('#').next().unwrap_or("").replace(['(', ')'], "");
                    symbols.extend(
                        cleaned
                            .split(',')
                            .filter_map(local_python)
                            .map(|name| (i + 1, name.to_owned())),
                    );
                }
            } else if let Some(m) = re!(r"^import\s+(.+)").captures(line) {
                excluded.insert(i);
                symbols.extend(
                    m[1].split('#')
                        .next()
                        .unwrap_or("")
                        .split(',')
                        .filter_map(local_python)
                        .map(|name| (i + 1, name.to_owned())),
                );
            }
            i += 1;
            continue;
        }
        if !line.starts_with("import ") {
            i += 1;
            continue;
        }
        excluded.insert(i);
        if line.starts_with("import type ") || re!(r#"^import\s+["']"#).is_match(line) {
            i += 1;
            continue;
        }
        let mut full = line.to_owned();
        let start = i;
        let mut end = i;
        while !full.contains("from") && end + 1 < raw.len() {
            end += 1;
            excluded.insert(end);
            full.push(' ');
            full.push_str(raw[end].trim());
        }
        if let Some(ns) = re!(r"import\s+\*\s+as\s+(\w+)\s+from").captures(&full) {
            symbols.push((start + 1, ns[1].to_owned()));
        } else {
            if let Some(m) = re!(r"import\s+(\w+)\s*(?:,\s*\{[^}]*\})?\s+from").captures(&full) {
                symbols.push((start + 1, m[1].to_owned()));
            }
            if let Some(named) = re!(r"\{([^}]+)\}").captures(&full) {
                for member in named[1].split(',') {
                    let local = re!(r"\s+as\s+")
                        .split(member.trim())
                        .last()
                        .unwrap_or("")
                        .trim();
                    let local = local.strip_prefix("type ").unwrap_or(local);
                    if re!(r"^\w+$").is_match(local) {
                        symbols.push((start + 1, local.to_owned()));
                    }
                }
            }
        }
        i += 1;
    }

    if symbols.is_empty() {
        return;
    }
    let mut references = References::new(symbols.iter().map(|(_, name)| name.as_str()));
    // Imported names cannot span a newline.
    for (i, line) in raw.iter().enumerate() {
        if !excluded.contains(&i) && references.search(line) {
            break;
        }
    }
    let public_api = source.file.path.rsplit('/').next() == Some("__init__.py");
    for (line, name) in &symbols {
        if references.contains(name)
            || (public_api && used_python_reexport(context, &source.file.path, name))
        {
            continue;
        }
        out.push(finding(
            source.file,
            "unused-import",
            Severity::Warning,
            *line,
            0,
            format!("Imported symbol '{name}' is never used"),
            if public_api {
                "Check whether this name is part of the public package API before removing it."
            } else {
                "Remove unused imports to keep the code clean"
            },
            !public_api,
        ));
    }
}

fn local_python(fragment: &str) -> Option<&str> {
    let name = re!(r"^([\w.]+)(?:\s+as\s+(\w+))?").captures(fragment.trim())?;
    let original = name.get(1)?.as_str();
    let alias = name.get(2).map(|value| value.as_str());
    if alias == Some(original) {
        return None;
    }
    let local = alias.unwrap_or(original).split('.').next()?;
    (!local.is_empty()).then_some(local)
}

fn used_python_reexport(context: &Context<'_>, source_path: &str, name: &str) -> bool {
    let rel = Path::new(source_path);
    let Some(package_dir) = rel.parent() else {
        return false;
    };
    let Some(package_name) = package_dir.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let Some(parent) = package_dir.parent() else {
        return false;
    };
    context.project_files.iter().any(|file| {
        if file.language != Language::Python || Path::new(&file.path).parent() != Some(parent) {
            return false;
        }
        let joined = file
            .text
            .lines()
            .map(str::trim)
            .collect::<Vec<_>>()
            .join(" ");
        re!(r"\bfrom\s+(\w+)\s+import\s+(\([^)]*\)|[^;\n]+)")
            .captures_iter(&joined)
            .any(|m| &m[1] == package_name && contains_name(&m[2], name))
    })
}

#[derive(Default)]
pub(super) struct ImportEnvironment {
    has_js: bool,
    root_project: PathBuf,
    js: BTreeMap<PathBuf, JsPackage>,
    py: python_resolution::Resolver,
    js_alias: js_resolution::Resolver,
    declare_modules: Vec<(PathBuf, String)>,
    workspace_packages: BTreeSet<String>,
}

#[derive(Default)]
struct JsPackage {
    deps: BTreeSet<String>,
    imports: Vec<String>,
    has_wasp: bool,
}

impl ImportEnvironment {
    pub(super) fn load(context: &Context<'_>) -> Self {
        let root = context
            .root
            .canonicalize()
            .unwrap_or_else(|_| context.root.to_owned());
        let mut env = Self {
            root_project: root,
            ..Self::default()
        };
        let js_files = context.files.iter().any(|file| is_js(file.language));
        let py_files = context
            .files
            .iter()
            .any(|file| file.language == Language::Python);
        if js_files {
            let candidates: BTreeSet<_> = context
                .project_candidates
                .iter()
                .map(Path::new)
                .filter(|path| path.file_name().is_some_and(|name| name == "package.json"))
                .chain(std::iter::once(Path::new("package.json")))
                .collect();
            for candidate in candidates {
                let dir = candidate.parent().unwrap_or(Path::new(""));
                let document = read_owned(&env.root_project, candidate)
                    .and_then(|content| serde_json::from_str::<serde_json::Value>(&content).ok());
                let Some(document) = document.filter(serde_json::Value::is_object) else {
                    if env
                        .root_project
                        .join(candidate)
                        .symlink_metadata()
                        .is_ok_and(|metadata| metadata.is_file() || metadata.is_symlink())
                    {
                        env.js.insert(dir.to_owned(), JsPackage::default());
                        env.has_js = true;
                    }
                    continue;
                };
                let package = JsPackage {
                    deps: [
                        "dependencies",
                        "devDependencies",
                        "peerDependencies",
                        "optionalDependencies",
                    ]
                    .iter()
                    .flat_map(|key| {
                        document
                            .get(key)
                            .and_then(|value| value.as_object())
                            .into_iter()
                            .flat_map(|deps| deps.keys().cloned())
                    })
                    .collect(),
                    imports: js_resolution::package_import_targets(
                        &document,
                        &env.root_project.join(dir),
                    ),
                    has_wasp: env.root_project.join(dir).join("main.wasp").is_file()
                        || document
                            .get("workspaces")
                            .is_some_and(|config| config.to_string().contains(".wasp")),
                };
                if let Some(name) = document.get("name").and_then(|s| s.as_str()) {
                    env.workspace_packages.insert(name.into());
                }
                env.js.insert(dir.to_owned(), package);
                env.has_js = true;
            }
        }
        if py_files {
            env.py = python_resolution::Resolver::load(&env.root_project);
        }
        if env.has_js {
            let empty = Path::new("");
            env.js_alias = js_resolution::Resolver::load(
                &env.root_project,
                std::iter::once(empty).chain(
                    env.js
                        .keys()
                        .map(PathBuf::as_path)
                        .filter(|dir| *dir != empty),
                ),
            );
            for file in context.project_files {
                if !is_js(file.language) || !file.text.contains("declare module") {
                    continue;
                }
                for m in
                    re!(r#"(?m)^\s*declare\s+module\s+["']([^"']+)["']"#).captures_iter(&file.text)
                {
                    env.declare_modules.push((
                        Path::new(&file.path)
                            .parent()
                            .unwrap_or(Path::new(""))
                            .to_owned(),
                        m[1].to_owned(),
                    ));
                }
            }
        }
        env
    }

    fn javascript_package(&self, path: &Path) -> Option<&JsPackage> {
        path.parent()?.ancestors().find_map(|dir| self.js.get(dir))
    }
}

fn read_owned(root: &Path, path: &Path) -> Option<String> {
    let target = root.join(path);
    let metadata = target.symlink_metadata().ok()?;
    if !metadata.is_file() || metadata.len() > 1_048_576 {
        return None;
    }
    let resolved = target.canonicalize().ok()?;
    if !resolved.starts_with(root) {
        return None;
    }
    std::fs::read_to_string(resolved).ok()
}

fn jsonc(content: &str) -> String {
    let temporary = SourceFile {
        path: "tsconfig.json".into(),
        language: Language::JavaScript,
        text: content.to_owned(),
    };
    let source = Source::new(&temporary);
    re!(r",\s*([}\]])")
        .replace_all(source.code(), "$1")
        .into_owned()
}

fn dependency_name(dependency: &str) -> Option<String> {
    let sample = dependency.trim();
    if sample.starts_with('-') {
        return None;
    }
    re!(r"^([A-Za-z0-9][A-Za-z0-9_.-]*)")
        .captures(sample)
        .map(|m| normalize_python(&m[1]))
}

fn normalize_python(name: &str) -> String {
    name.to_ascii_lowercase().replace('_', "-")
}

fn toml_at<'a>(value: &'a toml::Value, segments: &[&str]) -> Option<&'a toml::Value> {
    segments.iter().try_fold(value, |node, key| node.get(key))
}

fn collect_python_toml(doc: &toml::Value, deps: &mut BTreeSet<String>) {
    for name in [
        toml_at(doc, &["project", "name"]),
        toml_at(doc, &["tool", "poetry", "name"]),
    ]
    .into_iter()
    .flatten()
    .filter_map(toml::Value::as_str)
    .filter_map(dependency_name)
    {
        deps.insert(name);
    }
    let mut array = |node: Option<&toml::Value>| {
        if let Some(values) = node.and_then(|node| node.as_array()) {
            deps.extend(
                values
                    .iter()
                    .filter_map(|value| value.as_str())
                    .filter_map(dependency_name),
            );
        }
    };
    array(toml_at(doc, &["project", "dependencies"]));
    array(toml_at(doc, &["tool", "uv", "dev-dependencies"]));
    for path in [
        &["project", "optional-dependencies"][..],
        &["dependency-groups"][..],
    ] {
        if let Some(table) = toml_at(doc, path).and_then(|node| node.as_table()) {
            for (_, entries) in table {
                array(Some(entries));
            }
        }
    }
    let mut keys = |node: Option<&toml::Value>| {
        if let Some(table) = node.and_then(|node| node.as_table()) {
            deps.extend(table.keys().map(|name| normalize_python(name)));
        }
    };
    keys(toml_at(doc, &["tool", "poetry", "dependencies"]));
    keys(toml_at(doc, &["tool", "poetry", "dev-dependencies"]));
    keys(toml_at(doc, &["packages"]));
    keys(toml_at(doc, &["dev-packages"]));
    if let Some(groups) =
        toml_at(doc, &["tool", "poetry", "group"]).and_then(|node| node.as_table())
    {
        for (_, group) in groups {
            keys(group.get("dependencies"));
        }
    }
}

fn is_provided(context: &Context<'_>, name: &str, separator: char) -> bool {
    context
        .config
        .imports
        .get("provided")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str())
        .any(|allowed| {
            name == allowed
                || name
                    .strip_prefix(allowed)
                    .is_some_and(|part| part.starts_with(separator))
        })
}

fn report_unresolved(
    source: &Source<'_>,
    out: &mut Vec<Diagnostic>,
    line: usize,
    name: &str,
    python: bool,
) {
    let manifest = if python {
        "requirements files, pyproject.toml, or Pipfile and isn't Python stdlib"
    } else {
        "package.json"
    };
    out.push(finding(source.file, "hallucinated-import", Severity::Error, line, 1,
        format!("Imports \"{name}\" but it's not declared in {manifest}"),
        "Most often this is an LLM hallucinating a plausible-sounding package name. Either add the package to your manifest, or correct the import. If your runtime provides it, list it under imports.provided in the project configuration.", false));
}

fn detect_js_imports(
    context: &Context<'_>,
    env: &ImportEnvironment,
    source: &Source<'_>,
    out: &mut Vec<Diagnostic>,
) {
    let path = Path::new(&source.file.path);
    let empty = JsPackage::default();
    let package = env.javascript_package(path).unwrap_or(&empty);
    let patterns = [
        re!(r#"^\s*(import)\s+(?:[\w*{},\s]+\s+from\s+)?["']([^"']+)["']"#),
        re!(r#"\b(import|require)\s*\(\s*["']([^"']+)["']"#),
    ];
    for (i, (code, structure)) in source
        .code()
        .split('\n')
        .zip(source.structural().split('\n'))
        .enumerate()
    {
        if !structure.contains("import") && !structure.contains("require") {
            continue;
        }
        for pattern in patterns {
            for m in pattern.captures_iter(code) {
                let keyword = m.get(1).expect("keyword");
                let raw = &m[2];
                if structure.get(keyword.range()) != Some(keyword.as_str())
                    || raw.contains('\\')
                    || raw.contains(&['$', '{'][..])
                    || raw.chars().any(|ch| ch.is_whitespace())
                    || is_provided(context, raw, '/')
                {
                    continue;
                }
                let spec = raw.split('?').next().unwrap_or("");
                if spec.is_empty()
                    || spec.starts_with(['.', '/'])
                    || spec.starts_with("~/")
                    || [
                        "astro:", "virtual:", "bun:", "file:", "http:", "https:", "jsr:", "npm:",
                    ]
                    .iter()
                    .any(|prefix| spec.starts_with(prefix))
                    || data::NODE_BUILTINS.binary_search(&spec).is_ok()
                    || data::NODE_BUILTINS
                        .binary_search(&spec.strip_prefix("node:").unwrap_or(spec))
                        .is_ok()
                    || spec == "bun"
                {
                    continue;
                }
                if env.js_alias.matches(&env.root_project, path, spec)
                    || env.declare_modules.iter().any(|(dir, pattern)| {
                        alias_match(pattern, spec)
                            && (dir.as_os_str().is_empty()
                                || path.starts_with(dir)
                                || pattern.starts_with('*'))
                    })
                    || path.ancestors().any(|dir| {
                        env.js.get(dir).is_some_and(|package| {
                            package
                                .imports
                                .iter()
                                .any(|pattern| alias_match(pattern, spec))
                        })
                    })
                {
                    continue;
                }
                let pkg = if spec.starts_with('@') {
                    spec.match_indices('/')
                        .nth(1)
                        .map_or(spec, |(at, _)| &spec[..at])
                } else {
                    spec.split('/').next().unwrap_or("")
                };
                let type_pkg = format!("@types/{}", pkg.trim_start_matches('@').replace('/', "__"));
                let scoped_family = pkg.split_once('/').is_some_and(|(family, _)| {
                    family.starts_with('@')
                        && family != "@types"
                        && package.deps.iter().any(|dep| {
                            dep.strip_prefix(family)
                                .is_some_and(|suffix| suffix.starts_with('/'))
                        })
                });
                if package.deps.contains(pkg)
                    || env.workspace_packages.contains(pkg)
                    || scoped_family
                    || package.deps.contains(&type_pkg)
                    || pkg
                        .strip_prefix("@types/")
                        .is_some_and(|runtime| package.deps.contains(runtime))
                    || (pkg == "@prisma/client" && package.deps.contains("prisma"))
                    || (spec == "unfonts.css" && package.deps.contains("unplugin-fonts"))
                    || (spec.starts_with("~icons/") && package.deps.contains("unplugin-icons"))
                    || ((pkg == "wasp") && package.has_wasp)
                    || (pkg == "unist-util-visit"
                        && ["unified", "remark-cli", "@mdx-js/react", "@docusaurus/core"]
                            .iter()
                            .any(|pkg| package.deps.contains(*pkg)))
                    || (package
                        .deps
                        .iter()
                        .any(|dep| dep.starts_with("@docusaurus/"))
                        && ["@docusaurus/", "@theme/", "@theme-original/", "@site"]
                            .iter()
                            .any(|prefix| spec.starts_with(prefix)))
                {
                    continue;
                }
                report_unresolved(source, out, i + 1, pkg, false);
            }
        }
    }
}

fn alias_match(pattern: &str, name: &str) -> bool {
    pattern
        .split_once('*')
        .map_or(pattern == name, |(left, right)| {
            name.strip_prefix(left)
                .is_some_and(|tail| tail.ends_with(right))
        })
}

fn inline_python_requirements(raw: &str) -> Option<BTreeSet<String>> {
    let mut active = false;
    let mut meta = String::new();
    for line in raw.lines() {
        if line.trim_end() == "# /// script" {
            active = true;
            continue;
        }
        if !active {
            continue;
        }
        if line.trim_end() == "# ///" {
            let document: toml::Value = toml::from_str(&meta).ok()?;
            let document = document.get("dependencies")?.as_array()?;
            return Some(
                document
                    .iter()
                    .filter_map(|value| value.as_str())
                    .filter_map(dependency_name)
                    .collect(),
            );
        }
        let value = line.strip_prefix('#')?;
        meta.push_str(value.strip_prefix(' ').unwrap_or(value));
        meta.push('\n');
    }
    None
}

fn detect_python_imports(
    context: &Context<'_>,
    env: &ImportEnvironment,
    source: &Source<'_>,
    out: &mut Vec<Diagnostic>,
) {
    let path = Path::new(&source.file.path);
    let absolute = env.root_project.join(path);
    let Some((deps, import_root)) = inline_python_requirements(source.raw())
        .map(|deps| (deps, env.root_project.as_path()))
        .or_else(|| env.py.packages(path))
    else {
        return;
    };
    let mut type_only_indent = None;
    for (i, line) in source.structural().split('\n').enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        if type_only_indent.is_some_and(|level| indent(line) <= level) {
            type_only_indent = None;
        }
        if line.contains("TYPE_CHECKING")
            && re!(r"^\s*if\s+(?:[\w.]+\.)?TYPE_CHECKING\b").is_match(line)
        {
            type_only_indent = Some(indent(line));
            continue;
        }
        if type_only_indent.is_some() || !line.contains("import") {
            continue;
        }
        let from = re!(r"^\s*from\s+([\w.]+)\s+import\b").captures(line);
        let import = re!(r"^\s*import\s+([\w.,\s]+)$").captures(line);
        let specs = if let Some(ref m) = from {
            vec![m.get(1).expect("specifier").as_str()]
        } else if let Some(ref m) = import {
            m.get(1)
                .expect("specifier")
                .as_str()
                .split(',')
                .filter_map(|spec| spec.split_whitespace().next())
                .collect()
        } else {
            continue;
        };
        for spec in specs {
            if spec.starts_with('.') || is_provided(context, spec, '.') {
                continue;
            }
            let name = spec.split('.').next().unwrap_or("");
            let normal = normalize_python(name);
            if data::PYTHON_STDLIB.binary_search(&name).is_ok()
                || local_python_module(import_root, &absolute, spec)
                || deps.iter().any(|dep| {
                    dep == &normal
                        || dep
                            .strip_prefix(&normal)
                            .is_some_and(|suffix| suffix.starts_with('-'))
                })
                || data::PYTHON_DISTRIBUTIONS
                    .binary_search_by_key(&name, |(name, _)| *name)
                    .ok()
                    .or_else(|| {
                        data::PYTHON_DISTRIBUTIONS
                            .binary_search_by_key(&normal.as_str(), |(name, _)| *name)
                            .ok()
                    })
                    .is_some_and(|i| {
                        data::PYTHON_DISTRIBUTIONS[i]
                            .1
                            .iter()
                            .any(|dist| deps.contains(&normalize_python(dist)))
                    })
            {
                continue;
            }
            report_unresolved(source, out, i + 1, name, true);
        }
    }
}

fn local_python_module(import_root: &Path, file_path: &Path, spec: &str) -> bool {
    let module: PathBuf = spec.split('.').collect();
    file_path
        .parent()
        .into_iter()
        .flat_map(|path| path.ancestors())
        .take_while(|ancestor| ancestor.starts_with(import_root))
        .any(|ancestor| {
            let candidate = ancestor.join(&module);
            [&candidate, &candidate.with_extension("py")]
                .into_iter()
                .any(|path| {
                    path.symlink_metadata()
                        .ok()
                        .is_some_and(|m| !m.is_symlink() && (m.is_file() || m.is_dir()))
                        && path
                            .canonicalize()
                            .ok()
                            .is_some_and(|path| path.starts_with(import_root))
                })
        })
}

fn requirements_name(path: &str) -> bool {
    if !path
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("txt") || ext.eq_ignore_ascii_case("in"))
    {
        return false;
    }
    re!(r"(?i)^(?:[\w.-]*[-_.])?requirements(?:[-_.][\w.-]*)?\.(?:txt|in)$").is_match(path)
}

fn duplicate_requirements(context: &Context<'_>, out: &mut Vec<Diagnostic>) {
    let root = context
        .root
        .canonicalize()
        .unwrap_or_else(|_| context.root.to_owned());
    for name in context.candidates {
        let rel = Path::new(name);
        if !rel
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(requirements_name)
        {
            continue;
        }
        let Some(text) = read_owned(&root, rel) else {
            continue;
        };
        let mut first_lines = BTreeMap::new();
        let mut continued = false;
        for (i, line) in text.lines().enumerate() {
            let entry = line.trim();
            let continuation = continued;
            continued = entry.ends_with('\\');
            if continuation || !re!(r"^[A-Za-z0-9][\w.-]*(?:==[\w.+!-]+)?$").is_match(entry) {
                continue;
            }
            let first = *first_lines.entry(entry).or_insert(i + 1);
            if first != i + 1 {
                let file = SourceFile {
                    path: name.clone(),
                    language: Language::Python,
                    text: String::new(),
                };
                out.push(finding(
                    &file,
                    "duplicate-requirement",
                    Severity::Warning,
                    i + 1,
                    1,
                    format!("Requirement '{entry}' repeats line {first}"),
                    "Keep one copy of the identical requirement.",
                    false,
                ));
            }
        }
    }
}

fn stylesheet(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("css") || ext.eq_ignore_ascii_case("scss"))
}

fn css_without_comments(text: &str) -> String {
    re!(r"(?s)/\*.*?\*/")
        .replace_all(text, |span: &regex::Captures<'_>| {
            span[0]
                .chars()
                .map(|ch| if ch == '\n' { '\n' } else { ' ' })
                .collect::<String>()
        })
        .into_owned()
}

fn unused_css(context: &Context<'_>, out: &mut Vec<Diagnostic>) {
    if !context.candidates.iter().any(|name| stylesheet(name)) {
        return;
    }
    let root = context
        .root
        .canonicalize()
        .unwrap_or_else(|_| context.root.to_owned());
    let token = re!(r"\.(-?[A-Za-z_][\w-]*)");
    let utility = re!(
        r"^(?:m|p)(?:[trblxy])?-(?:\d|px|auto|\[)|^(?:w|h|min-w|min-h|max-w|max-h)-|^(?:text|bg|border|ring|from|via|to|fill|stroke)-(?:\[|(?:red|blue|green|gray|grey|slate|zinc|neutral|stone|amber|yellow|lime|emerald|teal|cyan|sky|indigo|violet|purple|fuchsia|pink|rose|orange|white|black|transparent|current)\b)|^(?:flex|grid|gap|space|inset|top|bottom|left|right|z|order|col|row|justify|items|content|self|place)-|^(?:rounded|shadow|opacity|leading|tracking|font|duration|delay|ease|translate|scale|rotate|skew|origin|cursor|select|overflow|object|aspect|columns|divide|backdrop|blur|brightness|contrast|grayscale|saturate|sepia)-|^(?:flex|grid|block|inline|hidden|table|contents|container|relative|absolute|fixed|sticky|static|truncate|italic|underline|uppercase|lowercase|capitalize|antialiased|sr-only|astro-[\w-]+|shiki)$"
    );
    let mut candidates = Vec::new();
    let mut styles = BTreeMap::new();
    for name in context.candidates.iter().filter(|name| stylesheet(name)) {
        let Some(text) = read_owned(&root, Path::new(name)) else {
            continue;
        };
        let text = css_without_comments(&text);
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for (i, line) in text.lines().enumerate() {
            for m in token.captures_iter(line) {
                let class_name = m.get(1).expect("class name").as_str();
                if !seen.insert(class_name)
                    || utility.is_match(class_name)
                    || ["group-", "peer-", "motion-"]
                        .iter()
                        .any(|prefix| class_name.contains(prefix))
                {
                    continue;
                }
                candidates.push((name, i + 1, class_name.to_owned()));
            }
        }
        styles.insert(name, text);
    }
    if candidates.is_empty() {
        return;
    }
    // A reference to any hyphenated prefix also contains the shortest one.
    // Keep overlapping matches (e.g. "card" inside "postcard").
    fn lookup_key(name: &str) -> &str {
        name.find('-').map_or(name, |at| &name[..=at])
    }
    let mut references = References::new(candidates.iter().map(|(_, _, class)| lookup_key(class)));
    let allow_ref = |path: &str| {
        let path = path.to_ascii_lowercase();
        path.rsplit_once('.').is_some_and(|(_, ext)| {
            matches!(
                ext,
                "ts" | "tsx"
                    | "js"
                    | "jsx"
                    | "mjs"
                    | "cjs"
                    | "astro"
                    | "vue"
                    | "svelte"
                    | "html"
                    | "htm"
                    | "php"
                    | "erb"
                    | "rb"
                    | "md"
                    | "mdx"
                    | "css"
                    | "scss"
            )
        })
    };
    for name in context
        .project_candidates
        .iter()
        .filter(|name| allow_ref(name))
    {
        if stylesheet(name) {
            let Some(text) = styles.remove(name).or_else(|| {
                read_owned(&root, Path::new(name)).map(|text| css_without_comments(&text))
            }) else {
                continue;
            };
            for line in text.lines() {
                let selector = !line.contains("@apply")
                    && (line.contains('{')
                        || re!(r"^\s*\.[\w-]").is_match(line)
                        || line.trim_end().ends_with(','));
                let reference = if selector {
                    token.replace_all(line, " ")
                } else {
                    line.into()
                };
                if references.search(&reference) {
                    return;
                }
            }
        } else if let Some(text) = read_owned(&root, Path::new(name))
            && references.search(&text)
        {
            return;
        }
    }

    for (name, line, class_name) in &candidates {
        if !references.contains(lookup_key(class_name)) {
            let file = SourceFile {
                path: (*name).clone(),
                language: Language::JavaScript,
                text: String::new(),
            };
            out.push(finding(&file, "unused-css", Severity::Warning, *line, 0,
                    format!("CSS class '.{class_name}' is defined but never referenced in the codebase"),
                    "Remove the dead CSS rule, or confirm the class is used dynamically and add a slopdetector-ignore comment.", false));
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        config::Config,
        engines::Context,
        model::{Language, SourceFile},
    };

    use super::{Source, duplicate_imports};

    #[test]
    fn distinguishes_js_type_value_and_namespace_imports() {
        let file = SourceFile {
            path: "src/module.ts".into(),
            language: Language::TypeScript,
            text: "import { x } from './lib';\nimport type { Foo } from './lib';\nimport * as other from './lib';\nimport { y } from './lib';\n".into(),
        };
        let mut out = Vec::new();
        duplicate_imports(&Source::new(&file), &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].line, 4);
        assert!(out[0].message.contains("line 1"));
    }

    #[test]
    fn python_detects_undeclared_packages_and_tracks_styles_project_wide() {
        let dir = tempfile::tempdir().expect("project");
        let files = [
            (
                "pyproject.toml",
                "[project]\nname=\"smoke-project\"\ndependencies=[\"pillow>=10\"]\n",
            ),
            (
                "main.py",
                "import json\nfrom PIL import Image\nimport invented_module\nif TYPE_CHECKING:\n    import dev_tool\n",
            ),
            (
                "theme.css",
                ".only-css { color: red }\n.dynamic-red { color: blue }\n",
            ),
            ("site.html", "<div class=\"dynamic-grape\"></div>\n"),
        ];
        for (name, body) in files {
            std::fs::write(dir.path().join(name), body).expect("fixture");
        }
        let source = SourceFile {
            path: "main.py".into(),
            language: Language::Python,
            text: files[1].1.into(),
        };
        let names = files.map(|(name, _)| name.to_owned());
        let config = Config::default();
        let context = Context {
            root: dir.path(),
            config: &config,
            files: std::slice::from_ref(&source),
            test_files: &[],
            project_files: std::slice::from_ref(&source),
            candidates: &names,
            project_candidates: &names,
            full_scan: true,
            jvm_security: false,
        };
        let mut out = Vec::new();
        super::check_file(
            &context,
            &super::ImportEnvironment::load(&context),
            &Source::new(&source),
            &mut out,
        );
        super::check_project(&context, &mut out);
        let missing: Vec<_> = out
            .iter()
            .filter(|d| d.rule == "ai-slop/hallucinated-import")
            .collect();
        assert_eq!(missing.len(), 1, "{missing:#?}");
        assert_eq!(missing[0].line, 3);
        assert!(missing[0].message.contains("invented_module"));
        let css: Vec<_> = out
            .iter()
            .filter(|d| d.rule == "ai-slop/unused-css")
            .collect();
        assert_eq!(css.len(), 1);
        assert!(css[0].message.contains("only-css"));
    }
}
