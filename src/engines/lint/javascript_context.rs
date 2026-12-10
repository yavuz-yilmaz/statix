use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::engines::Context;
use crate::engines::tools::mask_source;
use crate::model::{Diagnostic, Language};

static ESLINT_CONFIG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|/)(?:eslint\.config\.[cm]?[jt]s|\.eslintrc(?:\.(?:json|[cm]?[jt]s))?)$")
        .unwrap()
});
static GLOBAL_PROPERTY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?:"globals"|'globals'|\bglobals)\s*:\s*\{"#).unwrap());
static IGNORE_PROPERTY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:"(?:ignores|ignorePatterns)"|'(?:ignores|ignorePatterns)'|\b(?:ignores|ignorePatterns))\s*:\s*\["#).unwrap()
});
static GLOBAL_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?m)(?:^|,)\s*["']?([A-Za-z_$][\w$]*)["']?\s*:"#).unwrap());
static GLOBAL_SPREAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\.\.\.\s*globals\.([A-Za-z_$][\w$]*)").unwrap());
static STRING_LITERAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"["']([^"']+)["']"#).unwrap());
static AMBIENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^\s*(?:declare\s+)?(?:const|let|var|function|class)\s+([A-Za-z_$][\w$]*)")
        .unwrap()
});
static BUN_SCRIPT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[;&|()\s])bunx?\s").unwrap());
static GLOBAL_DIRECTIVE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/\*\s*globals?\s+([^*]*?)\*/").unwrap());
static UNDEF_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^['‘"`]([^'’"`]+)['’"`]"#).unwrap());
static ICON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^Icon[A-Z]").unwrap());
static SUPABASE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|/)supabase/functions/[^/]+/.+\.[cm]?[jt]sx?$").unwrap());
static SST_REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"///\s*<reference\s+path=["'][^"']*sst[\\/]+platform[\\/]+config\.d\.ts["']"#)
        .unwrap()
});
static SOLID_REF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^'([^']+)' is always 'undefined'").unwrap());
static DIRECTIVE_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([A-Za-z_$][\w$]*)(?:\s*:\s*([A-Za-z]+))?").unwrap());
const DECLARATIONS: &[&str] = &[
    "dependencies",
    "devDependencies",
    "peerDependencies",
    "optionalDependencies",
];

pub(super) struct Environment {
    pub globals: BTreeSet<String>,
    pub ignores: Vec<String>,
    has_icon_autoimports: bool,
    has_bun_types: bool,
    chrome_roots: Vec<String>,
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn keys(root: &Path, path: &str) -> HashSet<String> {
    let Some(package) = read_json(&root.join(path)) else {
        return HashSet::new();
    };
    DECLARATIONS
        .iter()
        .filter_map(|field| package[*field].as_object())
        .flat_map(|dependencies| dependencies.keys())
        .cloned()
        .collect()
}

fn delimited<'a>(content: &'a str, rule: &Regex, open: u8, close: u8) -> Vec<&'a str> {
    let mut groups = Vec::new();
    for property in rule.find_iter(content) {
        let start = property.end();
        let mut depth = 1u32;
        let mut quote = None;
        let mut escape = false;
        for (byte, ch) in content.as_bytes()[start..].iter().copied().enumerate() {
            if let Some(delimiter) = quote {
                if escape {
                    escape = false;
                } else if ch == b'\\' {
                    escape = true;
                } else if ch == delimiter {
                    quote = None;
                }
            } else if matches!(ch, b'\'' | b'"' | b'`') {
                quote = Some(ch);
            } else if ch == open {
                depth += 1;
            } else if ch == close {
                depth -= 1;
                if depth == 0 {
                    groups.push(&content[start..start + byte]);
                    break;
                }
            }
        }
    }
    groups
}

fn ambient_configs(content: &str, globals: &mut BTreeSet<String>, ignores: &mut Vec<String>) {
    let content = mask_source(content, Language::JavaScript, false);
    for group in delimited(&content, &GLOBAL_PROPERTY, b'{', b'}') {
        globals.extend(
            GLOBAL_KEY
                .captures_iter(group)
                .map(|name| name[1].to_owned())
                .filter(|name| name != "globals"),
        );
        for spread in GLOBAL_SPREAD.captures_iter(group) {
            let recognized: &[&str] = match &spread[1] {
                "jquery" => &["$", "jQuery"],
                "jest" => &[
                    "describe",
                    "it",
                    "expect",
                    "test",
                    "beforeAll",
                    "afterAll",
                    "beforeEach",
                    "afterEach",
                    "jest",
                ],
                "mocha" => &[
                    "describe",
                    "it",
                    "before",
                    "after",
                    "beforeEach",
                    "afterEach",
                ],
                _ => &[],
            };
            globals.extend(recognized.iter().map(|name| (*name).to_owned()));
        }
    }
    for group in delimited(&content, &IGNORE_PROPERTY, b'[', b']') {
        ignores.extend(
            STRING_LITERAL
                .captures_iter(group)
                .map(|item| item[1].to_owned()),
        );
    }
}

impl Environment {
    pub(super) fn load(context: &Context<'_>) -> Self {
        let mut globals = BTreeSet::new();
        let mut ignores = fs::read_to_string(context.root.join(".eslintignore"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let mut chrome_roots = Vec::new();
        let mut all_dependencies = keys(context.root, "package.json");
        let project_file_names = context.project_candidates;
        let mut seen_manifests = 0;
        for path in project_file_names {
            let name = path.rsplit('/').next().unwrap_or(path);
            if name == "package.json"
                && path != name
                && path.split('/').count() <= 5
                && seen_manifests < 1024
            {
                all_dependencies.extend(keys(context.root, path));
                seen_manifests += 1;
            } else if name == "manifest.json"
                && let Some(manifest) = read_json(&context.root.join(path))
                && manifest["manifest_version"].is_number()
                && ["background", "content_scripts", "permissions"]
                    .iter()
                    .any(|key| manifest.get(key).is_some())
            {
                chrome_roots.push(path.strip_suffix(name).unwrap_or_default().into());
            } else if ESLINT_CONFIG.is_match(path)
                && let Ok(content) = fs::read_to_string(context.root.join(path))
            {
                ambient_configs(&content, &mut globals, &mut ignores);
            }
        }
        let root_dependencies = keys(context.root, "package.json");
        for file in context
            .project_files
            .iter()
            .filter(|file| file.path.ends_with(".d.ts"))
        {
            for matched in AMBIENT.captures_iter(&file.text) {
                globals.insert(matched[1].into());
            }
        }
        let has_icon_autoimports = all_dependencies.contains("unplugin-icons");
        let has_bun_types =
            all_dependencies.contains("@types/bun") || all_dependencies.contains("bun-types");
        let root_bun_types =
            root_dependencies.contains("@types/bun") || root_dependencies.contains("bun-types");
        let bun_project = read_json(&context.root.join("package.json")).is_some_and(|package| {
            package["packageManager"]
                .as_str()
                .is_some_and(|name| name.to_ascii_lowercase().starts_with("bun@"))
                || package["scripts"].as_object().is_some_and(|scripts| {
                    scripts
                        .values()
                        .filter_map(Value::as_str)
                        .any(|script| BUN_SCRIPT.is_match(script))
                })
        });
        if root_bun_types
            || bun_project
            || project_file_names.iter().any(|path| {
                matches!(
                    path.rsplit('/').next(),
                    Some("bun.lock" | "bun.lockb" | "bunfig.toml")
                )
            })
        {
            globals.insert("Bun".into());
        }
        if project_file_names
            .iter()
            .any(|path| matches!(path.rsplit('/').next(), Some("deno.json" | "deno.jsonc")))
        {
            globals.insert("Deno".into());
        }
        if project_file_names
            .iter()
            .any(|path| path.rsplit('/').next() == Some("sst.config.ts"))
        {
            globals.extend(
                [
                    "$app",
                    "$config",
                    "$dev",
                    "$interpolate",
                    "$resolve",
                    "$jsonParse",
                    "$jsonStringify",
                    "aws",
                    "cloudflare",
                    "docker",
                    "random",
                    "sst",
                    "vercel",
                    "pulumi",
                ]
                .map(str::to_owned),
            );
        }
        Self {
            globals,
            ignores,
            has_icon_autoimports,
            has_bun_types,
            chrome_roots,
        }
    }

    pub(super) fn false_positive(&self, context: &Context<'_>, diagnostic: &Diagnostic) -> bool {
        if diagnostic.rule == "eslint/no-undef" {
            let Some(name) = UNDEF_NAME.captures(&diagnostic.message) else {
                return false;
            };
            let name = &name[1];
            if (self.has_icon_autoimports && ICON.is_match(name))
                || (self.has_bun_types && name == "Bun")
                || (name == "Deno" && SUPABASE.is_match(&diagnostic.file_path))
                || (name == "chrome"
                    && self
                        .chrome_roots
                        .iter()
                        .any(|directory| diagnostic.file_path.starts_with(directory)))
            {
                return true;
            }
            if let Some(file) = context
                .project_files
                .iter()
                .find(|file| file.path == diagnostic.file_path)
            {
                let header_size = file.text.len().min(512);
                let header = String::from_utf8_lossy(&file.text.as_bytes()[..header_size]);
                if SST_REFERENCE.is_match(&header) {
                    return true;
                }
                let comment_mask = mask_source(&file.text, file.language, false);
                let complete_mask = mask_source(&file.text, file.language, true);
                for matched in GLOBAL_DIRECTIVE.captures_iter(&file.text) {
                    let Some(block) = matched.get(0) else {
                        continue;
                    };
                    if comment_mask.as_bytes()[block.start()] != b' '
                        || complete_mask.as_bytes()[block.start()] != b' '
                    {
                        continue;
                    }
                    if DIRECTIVE_TOKEN.captures_iter(&matched[1]).any(|token| {
                        &token[1] == name
                            && token.get(2).is_none_or(|value| value.as_str() != "off")
                    }) {
                        return true;
                    }
                }
            }
        }
        if diagnostic.rule == "eslint/no-unassigned-vars"
            && let Some(name) = SOLID_REF.captures(&diagnostic.message)
            && let Some(file) = context
                .project_files
                .iter()
                .find(|file| file.path == diagnostic.file_path)
        {
            let escaped = regex::escape(&name[1]);
            return Regex::new(&format!(r"\bref=\{{\s*{escaped}\s*\}}"))
                .is_ok_and(|pattern| pattern.is_match(&file.text));
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_eslint_static_globals_and_ignores_without_loading_project_code() {
        let source = r#"export default [{ languageOptions: { globals: { ping: "readonly", ...globals.jquery } },
          ignores: ["scripts/*.js", "!scripts/ok.js"] }];"#;
        let mut globals = BTreeSet::new();
        let mut ignores = Vec::new();
        ambient_configs(source, &mut globals, &mut ignores);
        assert!(globals.contains("ping"));
        assert!(globals.contains("jQuery"));
        assert_eq!(ignores, vec!["scripts/*.js", "!scripts/ok.js"]);
    }
}
