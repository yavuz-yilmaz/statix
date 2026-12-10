use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::model::{Language, SourceFile};

use super::{alias_match, jsonc, read_owned};
use crate::engines::ai_slop::compiled::matching_delimiter;
use crate::engines::ai_slop::lex::Source;

const VITE_CONFIGS: &[&str] = &[
    "vite.config.ts",
    "vite.config.js",
    "vite.config.mts",
    "vite.config.mjs",
    "vite.config.cts",
    "vite.config.cjs",
    "vite.shared.ts",
    "vite.shared.js",
];
const JS_SUFFIXES: &[&str] = &[
    ".ts",
    ".tsx",
    ".js",
    ".jsx",
    ".mjs",
    ".cjs",
    ".json",
    "/index.ts",
    "/index.tsx",
    "/index.js",
    "/index.jsx",
];

#[derive(Default)]
pub(super) struct Resolver {
    paths: BTreeMap<PathBuf, Vec<String>>,
    vite: BTreeMap<PathBuf, Vec<String>>,
    base_urls: BTreeMap<PathBuf, Vec<PathBuf>>,
}

impl Resolver {
    pub fn load<'a>(root: &Path, directories: impl IntoIterator<Item = &'a Path>) -> Self {
        let mut resolver = Self::default();
        for directory in directories {
            for name in ["tsconfig.json", "jsconfig.json"] {
                resolver.load_path_config(root, directory, &directory.join(name));
            }
            for name in VITE_CONFIGS {
                resolver.load_vite_config(root, directory, &directory.join(name));
            }
        }
        resolver
    }

    fn load_path_config(&mut self, root: &Path, scope: &Path, config: &Path) {
        let mut chain = Vec::new();
        read_chain(root, config, 0, &mut BTreeSet::new(), &mut chain);
        let option = |key| {
            chain.iter().rev().find_map(|(config, value)| {
                value
                    .get("compilerOptions")?
                    .get(key)
                    .map(|value| (config.as_path(), value))
            })
        };
        let base_dir = option("baseUrl").and_then(|(file, value)| {
            let path = resolve(root, file.parent()?, value.as_str()?)?;
            let metadata = path.symlink_metadata().ok()?;
            if !metadata.is_dir() {
                return None;
            }
            path.canonicalize()
                .ok()
                .filter(|target| target.starts_with(root))
        });
        if let Some((file, paths)) = option("paths")
            && let Some(entries) = paths.as_object()
            && let Some(directory) = base_dir.clone().or_else(|| Some(root.join(file.parent()?)))
        {
            for (pattern, targets) in entries {
                let valid = targets
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .any(|target| {
                        bounded_target(root, &directory, &target.replace('*', "__slopdetector__"))
                    });
                if valid {
                    self.paths
                        .entry(scope.into())
                        .or_default()
                        .push(pattern.to_owned());
                }
            }
        }
        if let Some(base_dir) = base_dir {
            self.base_urls
                .entry(scope.into())
                .or_default()
                .push(base_dir);
        }
    }

    fn load_vite_config(&mut self, root: &Path, scope: &Path, candidate: &Path) {
        let Some(text) = read_owned(root, candidate) else {
            return;
        };
        let file = SourceFile {
            path: candidate.to_string_lossy().into(),
            language: Language::TypeScript,
            text,
        };
        let source = Source::new(&file);
        let structural = source.structural();
        let comments_masked = source.code();
        let config_dir = root.join(scope);
        let targets = self.vite.entry(scope.into()).or_default();
        let object = re!(
            r#"(?m)(?:^|[,{\n]\s*)(?:(?:"([^"]+)"|'([^']+)')|([A-Za-z_$][\w$-]*))\s*:\s*(path\.resolve\s*\((?:process\.cwd\(\)|[^)])*\)|fileURLToPath\s*\(\s*new\s+URL\s*\([^)]*\)\s*\)|new\s+URL\s*\([^)]*\)|"[^"]+"|'[^']+')"#
        );
        let array = re!(
            r#"(?s)\{\s*find\s*:\s*(?:"([^"]+)"|'([^']+)').*?replacement\s*:\s*(path\.resolve\s*\((?:process\.cwd\(\)|[^)])*\)|fileURLToPath\s*\(\s*new\s+URL\s*\([^)]*\)\s*\)|new\s+URL\s*\([^)]*\)|"[^"]+"|'[^']+').*?\}"#
        );
        for opener in re!(r"\b(?:alias|aliases)\s*[:=]\s*[\[{]").find_iter(structural) {
            let open = opener.end() - 1;
            let Some(close) = matching_delimiter(structural, open) else {
                continue;
            };
            let block = &comments_masked[open..=close];
            let is_array = block.starts_with('[');
            let pattern = if is_array { array } else { object };
            for entry in pattern.captures_iter(block) {
                let key = entry
                    .get(1)
                    .or_else(|| entry.get(2))
                    .or_else(|| (!is_array).then(|| entry.get(3)).flatten());
                let (Some(key), Some(replacement)) = (key, entry.get(if is_array { 3 } else { 4 }))
                else {
                    continue;
                };
                if local_alias_target(root, &config_dir, replacement.as_str()) {
                    targets.push(key.as_str().into());
                }
            }
        }
    }

    pub fn matches(&self, root: &Path, path: &Path, import: &str) -> bool {
        path.ancestors().any(|scope| {
            if self
                .paths
                .get(scope)
                .is_some_and(|aliases| aliases.iter().any(|pattern| alias_match(pattern, import)))
            {
                return true;
            }
            if self.vite.get(scope).is_some_and(|aliases| {
                aliases.iter().any(|pattern| {
                    alias_match(pattern, import)
                        || (!pattern.contains('*')
                            && import.strip_prefix(pattern).is_some_and(|rest| {
                                pattern.ends_with('/') || rest.starts_with('/')
                            }))
                })
            }) {
                return true;
            }
            !import.starts_with(['.', '/', '@'])
                && self.base_urls.get(scope).is_some_and(|bases| {
                    bases.iter().any(|base| {
                        JS_SUFFIXES.iter().any(|suffix| {
                            let Some(candidate) = resolve(root, base, &format!("{import}{suffix}"))
                            else {
                                return false;
                            };
                            candidate.symlink_metadata().is_ok_and(|metadata| {
                                (metadata.is_file() || metadata.is_dir())
                                    && candidate
                                        .canonicalize()
                                        .is_ok_and(|target| target.starts_with(root))
                            })
                        })
                    })
                })
        })
    }
}

fn read_chain(
    root: &Path,
    config: &Path,
    depth: usize,
    visited: &mut BTreeSet<PathBuf>,
    chain: &mut Vec<(PathBuf, Value)>,
) {
    if depth > 16 || visited.len() >= 128 {
        return;
    }
    let Some(canonical) = resolve(root, root, &config.to_string_lossy())
        .filter(|candidate| {
            candidate
                .symlink_metadata()
                .is_ok_and(|meta| meta.is_file())
        })
        .and_then(|candidate| candidate.canonicalize().ok())
        .filter(|candidate| candidate.starts_with(root))
    else {
        return;
    };
    if !visited.insert(canonical.clone()) {
        return;
    }
    let Some(text) = read_owned(root, &canonical) else {
        return;
    };
    let Ok(value) = serde_json::from_str::<Value>(&jsonc(&text)) else {
        return;
    };
    let base = canonical.parent().expect("config inside existing project");
    for extend in value
        .get("extends")
        .into_iter()
        .flat_map(|value| {
            value
                .as_array()
                .map_or_else(|| vec![value], |values| values.iter().collect())
        })
        .filter_map(Value::as_str)
    {
        let Some(target) = resolve(root, base, extend) else {
            continue;
        };
        let target = if target
            .extension()
            .is_some_and(|extension| extension == "json")
            || target.is_file()
        {
            target
        } else {
            PathBuf::from(format!("{}.json", target.display()))
        };
        read_chain(root, &target, depth + 1, visited, chain);
    }
    chain.push((canonical, value));
}

pub(super) fn resolve(root: &Path, directory: &Path, input: &str) -> Option<PathBuf> {
    let candidate = directory.join(input);
    let mut normalized = PathBuf::new();
    for component in candidate.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() || !normalized.has_root() {
                    return None;
                }
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    normalized.starts_with(root).then_some(normalized)
}

pub(super) fn bounded_target(root: &Path, directory: &Path, input: &str) -> bool {
    let Some(candidate) = resolve(root, directory, input) else {
        return false;
    };
    for existing in candidate.ancestors() {
        match existing.symlink_metadata() {
            Ok(meta) => {
                if existing == candidate && meta.is_symlink() {
                    return false;
                }
                return existing
                    .canonicalize()
                    .is_ok_and(|target| target.starts_with(root));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return false,
        }
    }
    false
}

fn literal(value: &str) -> Option<&str> {
    let value = value.trim();
    let quote = value.chars().next()?;
    if !matches!(quote, '\'' | '"') {
        return None;
    }
    value
        .get(1..)?
        .strip_suffix(quote)
        .filter(|text| !text.contains(quote))
}

fn local_alias_target(root: &Path, config_dir: &Path, replacement: &str) -> bool {
    if let Some(args) = re!(r"(?s)^\s*path\.resolve\s*\((.*)\)\s*$").captures(replacement) {
        let rest = args[1].trim();
        let config_base = re!(r"^(?:__dirname|import\.meta\.dirname)\b").find(rest);
        let cwd = re!(r"^process\.cwd\s*\(\s*\)").find(rest);
        let base = if config_base.is_some() {
            config_dir
        } else {
            root
        };
        let mut rest = config_base.or(cwd).map_or(rest, |head| &rest[head.end()..]);
        let mut directory = base.to_owned();
        let mut at_least_one = false;
        while !rest.trim().is_empty() {
            let Some(argument) = re!(r#"^\s*,?\s*(?:"([^"]+)"|'([^']+)')"#).captures(rest) else {
                return false;
            };
            let part = argument
                .get(1)
                .or_else(|| argument.get(2))
                .expect("quoted argument")
                .as_str();
            directory.push(part);
            rest = &rest[argument.get(0).expect("matched").end()..];
            at_least_one = true;
        }
        return at_least_one && bounded_target(root, root, &directory.to_string_lossy());
    }
    if let Some(args) =
        re!(r#"new\s+URL\s*\(\s*(?:"([^"]+)"|'([^']+)')\s*,\s*import\.meta\.url\s*\)"#)
            .captures(replacement)
    {
        let part = args
            .get(1)
            .or_else(|| args.get(2))
            .expect("URL literal")
            .as_str();
        return (part.starts_with("./") || part.starts_with("../"))
            && bounded_target(root, config_dir, part);
    }
    let Some(target) = literal(replacement) else {
        return false;
    };
    if let Some(target) = target
        .strip_prefix("~/")
        .or_else(|| target.strip_prefix("@/"))
    {
        return bounded_target(root, config_dir, target);
    }
    target.starts_with(['.', '/']) && bounded_target(root, config_dir, target)
}

pub(super) fn package_import_targets(package: &Value, scope: &Path) -> Vec<String> {
    package
        .get("imports")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(key, value)| {
            key.starts_with('#')
                && *key != "#"
                && !key.starts_with("#/")
                && valid_package_target(value, scope)
        })
        .map(|(key, _)| key.to_owned())
        .collect()
}

fn valid_package_target(root: &Value, scope: &Path) -> bool {
    let mut pending = vec![(root, 0)];
    let mut nodes = 0;
    let mut claimed = false;
    while let Some((value, depth)) = pending.pop() {
        nodes += 1;
        if depth > 32 || nodes > 1024 {
            return false;
        }
        match value {
            Value::String(value) if value.starts_with("./") => {
                claimed |= bounded_target(scope, scope, &value.replace('*', "__slopdetector__"));
            }
            Value::String(value) => {
                let url = re!(r"(?i)^[a-z][a-z0-9+.-]*:").is_match(value);
                claimed |= !value.starts_with("../")
                    && !value.starts_with('/')
                    && !(url && !value.starts_with("node:"))
                    && !matches!(value.as_str(), "." | "..");
            }
            Value::Array(children) => {
                pending.extend(children.iter().map(|value| (value, depth + 1)))
            }
            Value::Object(children) => {
                pending.extend(children.values().map(|value| (value, depth + 1)))
            }
            _ => {}
        }
    }
    claimed
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Path, Resolver, package_import_targets};

    fn write(root: &Path, file: &str, body: &str) {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("directory");
        std::fs::write(path, body).expect("fixture");
    }

    #[test]
    fn tsconfig_inheritance_and_base_url_are_scoped_and_bounded() {
        let root = tempfile::tempdir().expect("workspace");
        let project = root.path();
        write(
            project,
            "config/base.json",
            r#"{
            "compilerOptions": {
              "baseUrl": "../packages/app/src",
              "paths": {"@local/*": ["./internal/*"], "escaped/*": ["../../../../outside/*"]}
            },
        }"#,
        );
        write(
            project,
            "packages/app/tsconfig.json",
            r#"{"extends":"../../config/base"}"#,
        );
        write(
            project,
            "packages/app/src/helper.ts",
            "export const helper = true;",
        );
        let resolver = Resolver::load(project, [Path::new("packages/app")]);
        let application = Path::new("packages/app/index.ts");
        assert!(resolver.matches(project, application, "@local/foo"));
        assert!(resolver.matches(project, application, "helper"));
        assert!(!resolver.matches(project, application, "escaped/foo"));
        assert!(!resolver.matches(project, Path::new("packages/cli/index.ts"), "helper"));
        assert!(!resolver.matches(project, Path::new("packages/cli/index.ts"), "@local/foo"));
    }

    #[test]
    fn package_import_targets_respect_module_namespace_and_package_boundary() {
        let root = tempfile::tempdir().expect("workspace");
        let app = root.path().join("packages/app");
        std::fs::create_dir_all(&app).expect("package");
        let package = json!({
            "name": "app",
            "imports": {
                "#internal/*": {"default":"./src/*.js", "types":"./src/*.ts"},
                "#ghost":"./../../outside/value",
                "#registry":"npm:other",
                "#external":"legit/runtime",
                "#":"./src/index.js",
                "#/ignored":"./src/index.js",
                "#builtin":"node:fs"
            }
        });
        let mut valid = package_import_targets(&package, &app);
        valid.sort();
        assert_eq!(valid, ["#builtin", "#external", "#internal/*"]);

        let mut nested = json!("./src/index.js");
        for _ in 0..34 {
            nested = json!([nested]);
        }
        let package = json!({"imports": {"#nested": nested}});
        assert!(package_import_targets(&package, &app).is_empty());
    }

    #[test]
    fn vite_static_aliases_accept_local_targets_only() {
        let root = tempfile::tempdir().expect("workspace");
        let project = root.path();
        write(
            project,
            "vite.config.ts",
            r#"
          const example = `alias: { fromString: "./src" }`;
          // alias: { fromComment: "./src" };
          export default { resolve: { alias: {
            local: fileURLToPath(new URL("./src", import.meta.url)),
            ghost: fileURLToPath(new URL("file:///tmp/outside-module", import.meta.url))
          } } };
        "#,
        );
        write(
            project,
            "vite.shared.ts",
            r#"
          export const aliases = [
            { find: "utils", replacement: path.resolve(__dirname, "./src") },
            { find: "escape", replacement: path.resolve(__dirname, "../../src") }
          ];
        "#,
        );
        let resolver = Resolver::load(project, [Path::new("")]);
        for valid in ["local", "local/util", "utils", "utils/file"] {
            assert!(
                resolver.matches(project, Path::new("app.ts"), valid),
                "{valid}"
            );
        }
        for invalid in [
            "ghost",
            "ghost/value",
            "escape/value",
            "fromString",
            "fromComment",
        ] {
            assert!(
                !resolver.matches(project, Path::new("app.ts"), invalid),
                "{invalid}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn alias_files_and_target_symlinks_stay_inside_root() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().expect("workspace");
        let external = tempfile::tempdir().expect("external workspace");
        write(
            external.path(),
            "outside.json",
            r#"{"compilerOptions":{"paths":{"outside":["./missing.ts"]}}}"#,
        );
        write(
            root.path(),
            "tsconfig.json",
            r#"{"compilerOptions":{"paths":{"escape/*":["link/*"],"last":["./direct.ts"]}}}"#,
        );
        symlink(external.path(), root.path().join("link")).expect("external directory link");
        symlink(
            external.path().join("outside.json"),
            root.path().join("jsconfig.json"),
        )
        .expect("config link");
        symlink(
            external.path().join("outside.json"),
            root.path().join("direct.ts"),
        )
        .expect("file link");
        let resolver = Resolver::load(root.path(), [Path::new("")]);
        for alias in ["outside", "escape/other", "last"] {
            assert!(
                !resolver.matches(root.path(), Path::new("module.ts"), alias),
                "{alias}"
            );
        }
    }
}
