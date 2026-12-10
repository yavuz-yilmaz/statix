use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;

use crate::model::{Diagnostic, Language};

static JS_IMPORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)^(\s*import\s+)(.+?)(\s+from\s+['"][^'"\r\n]+['"]\s*;?[ \t]*)$"#).unwrap()
});
static IMPORT_FROM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\s+from\s+['"]([^'"\r\n]+)['"]"#).unwrap());
static PY_FROM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)^(from\s+[\w.]+\s+import\s+)(.+)$").unwrap());
static PY_IMPORT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)^(import\s+)(.+)$").unwrap());
static UNUSED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^Imported symbol '([^']+)' is never used$").unwrap());
static CONSOLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*console\.(?:log|debug|info|trace|dir|table)\s*\(").unwrap());
static IMPORTANT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\b(?:error|err|fail|failed|failure|fatal|crash|exception|not found|missing|invalid|",
        r"unable|cannot|denied|unauthorized|forbidden|refused|rejected|timeout|timed out)\b"
    ))
    .unwrap()
});

pub(super) fn revise(
    language: Language,
    file_name: &str,
    text: &str,
    diagnostics: &[&Diagnostic],
    safe: bool,
) -> String {
    let lines: Vec<_> = text.split_inclusive('\n').collect();
    let mut groups = BTreeMap::<usize, Vec<&Diagnostic>>::new();
    for diagnostic in diagnostics
        .iter()
        .copied()
        .filter(|d| d.fixable && d.line > 0)
    {
        groups
            .entry(diagnostic.line - 1)
            .or_default()
            .push(diagnostic);
    }

    let mut output = String::new();
    let mut index = 0;
    while let Some(line) = lines.get(index) {
        if let Some(findings) = groups.get(&index)
            && let Some((end, replacement)) =
                replace_span(language, file_name, &lines, index, findings, safe)
        {
            output.push_str(&replacement);
            index = end;
            continue;
        }
        output.push_str(line);
        index += 1;
    }
    let duplicate_modules: BTreeSet<_> = groups
        .iter()
        .filter(|(_, group)| {
            group
                .iter()
                .any(|finding| finding.rule == "ai-slop/duplicate-import")
        })
        .filter_map(|(index, _)| lines.get(*index))
        .filter_map(|line| js_named_import(line).map(|import| import.module.to_owned()))
        .collect();
    if matches!(language, Language::JavaScript | Language::TypeScript)
        && !duplicate_modules.is_empty()
    {
        merge_js_imports(&output, &duplicate_modules)
    } else {
        output
    }
}

fn replace_span(
    language: Language,
    file_name: &str,
    lines: &[&str],
    index: usize,
    findings: &[&Diagnostic],
    safe: bool,
) -> Option<(usize, String)> {
    let contains = |rule: &str| findings.iter().any(|finding| finding.rule == rule);
    let line = lines[index];
    if contains("ai-slop/narrative-comment")
        && let Some(end) = comment_span(language, lines, index)
    {
        return Some((end, String::new()));
    }
    if !safe && contains("ai-slop/trivial-comment") && removable_comment(language, line) {
        return Some((index + 1, String::new()));
    }
    if !safe
        && contains("ai-slop/console-leftover")
        && let Some(replacement) = remove_console(lines, index)
    {
        return Some((index + 1, replacement));
    }

    if language == Language::Python && file_name == "__init__.py" {
        return None;
    }
    if contains("ai-slop/duplicate-import")
        && let Some(end) = duplicate_line(lines, index)
    {
        return Some((end, String::new()));
    }
    let unused: BTreeSet<_> = findings
        .iter()
        .filter(|finding| finding.rule == "ai-slop/unused-import")
        .filter_map(|finding| {
            UNUSED
                .captures(&finding.message)
                .and_then(|c| c.get(1))
                .map(|m| m.as_str())
        })
        .collect();
    if unused.is_empty() {
        return None;
    }
    let end = import_end(language, lines, index)?;
    let statement = lines[index..end].concat();
    let ending = if statement.ends_with("\r\n") {
        "\r\n"
    } else if statement.ends_with('\n') {
        "\n"
    } else {
        ""
    };
    let text = statement.trim_end_matches(['\n', '\r']);
    let rewritten = match language {
        Language::JavaScript | Language::TypeScript => rewrite_js(text, &unused)?,
        Language::Python => rewrite_python(text, &unused)?,
        _ => return None,
    };
    Some((end, rewritten.map_or(String::new(), |text| text + ending)))
}

fn import_end(language: Language, lines: &[&str], start: usize) -> Option<usize> {
    let first = lines[start];
    if language == Language::Python {
        if !(first.starts_with("from ") || first.starts_with("import ")) {
            // Removing the sole statement from an indented suite would produce invalid Python.
            return None;
        }
        if !first.contains('(') || first.contains(')') {
            return Some(start + 1);
        }
        return lines[start..]
            .iter()
            .take(100)
            .position(|line| line.contains(')'))
            .map(|n| start + n + 1);
    }
    if !matches!(language, Language::JavaScript | Language::TypeScript)
        || !first.trim_start().starts_with("import ")
    {
        return None;
    }
    let mut text = String::new();
    for (n, line) in lines[start..].iter().take(100).enumerate() {
        text.push_str(line);
        if JS_IMPORT.is_match(text.trim_end_matches(['\n', '\r'])) {
            return Some(start + n + 1);
        }
        if n > 0 && line.trim_start().starts_with("import ") {
            break;
        }
    }
    None
}

fn rewrite_js(text: &str, unused: &BTreeSet<&str>) -> Option<Option<String>> {
    if text.contains("//") || text.contains("/*") {
        return None;
    }
    let parts = JS_IMPORT.captures(text)?;
    let type_only = parts[2].starts_with("type ");
    let clause = parts[2].strip_prefix("type ").unwrap_or(&parts[2]).trim();
    let mut retained = Vec::new();
    if let Some((prefix, named)) = clause.split_once('{') {
        let default = prefix.trim().trim_end_matches(',').trim();
        if !default.is_empty() && !unused.contains(default) {
            retained.push(default.to_owned());
        }
        let named = named.trim().strip_suffix('}')?;
        let retained_names = retained_specifiers(named, unused)?;
        if !retained_names.is_empty() {
            retained.push(format!("{{ {} }}", retained_names.join(", ")));
        }
    } else {
        for part in clause.split(',').map(str::trim) {
            let local = part.strip_prefix("* as ").unwrap_or(part);
            if !identifier(local) {
                return None;
            }
            if !unused.contains(local) {
                retained.push(part.to_owned());
            }
        }
    }
    if retained.join(", ").trim() == clause {
        return None;
    }
    Some((!retained.is_empty()).then(|| {
        format!(
            "{}{}{}{}",
            &parts[1],
            if type_only { "type " } else { "" },
            retained.join(", "),
            &parts[3]
        )
    }))
}

fn rewrite_python(text: &str, unused: &BTreeSet<&str>) -> Option<Option<String>> {
    if text.contains(['#', '\\', ';']) {
        return None;
    }
    let parts = PY_FROM
        .captures(text)
        .or_else(|| PY_IMPORT.captures(text))?;
    let body = parts[2].trim();
    let terms = body
        .strip_prefix('(')
        .and_then(|v| v.strip_suffix(')'))
        .unwrap_or(body);
    let retained = retained_specifiers(terms, unused)?;
    if retained.join(", ") == terms {
        return None;
    }
    Some((!retained.is_empty()).then(|| format!("{}{}", &parts[1], retained.join(", "))))
}

fn retained_specifiers<'a>(text: &'a str, unused: &BTreeSet<&str>) -> Option<Vec<&'a str>> {
    let mut kept = Vec::new();
    for part in text
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        let raw = part.strip_prefix("type ").unwrap_or(part);
        let words: Vec<_> = raw.split_whitespace().collect();
        let local = match words.as_slice() {
            [symbol] => symbol.split('.').next()?,
            [_, "as", alias] => alias,
            _ => return None,
        };
        if !identifier(local) {
            return None;
        }
        if !unused.contains(local) {
            kept.push(part);
        }
    }
    Some(kept)
}

fn identifier(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$'))
}

fn duplicate_line(lines: &[&str], index: usize) -> Option<usize> {
    let line = lines[index].trim();
    if !(line.starts_with("import ") || line.starts_with("from ")) {
        return None;
    }
    lines[..index]
        .iter()
        .any(|before| before.trim() == line)
        .then_some(index + 1)
}

struct NamedImport<'a> {
    prefix: &'a str,
    default: Option<&'a str>,
    names: BTreeMap<&'a str, &'a str>,
    module: &'a str,
    tail: &'a str,
    newline: &'a str,
}

fn js_named_import(line: &str) -> Option<NamedImport<'_>> {
    let text = line.trim_end_matches(['\r', '\n']);
    if text.contains("//") || text.contains("/*") {
        return None;
    }
    let captures = JS_IMPORT.captures(text)?;
    let from = captures.get(3)?.as_str();
    let module = IMPORT_FROM.captures(from)?.get(1)?.as_str();
    let clause = captures.get(2)?.as_str();
    if clause.starts_with("type ") {
        return None;
    }
    let (default, list) = clause.split_once('{')?;
    let default = default.trim().trim_end_matches(',').trim();
    if !default.is_empty() && !identifier(default) {
        return None;
    }
    let mut names = BTreeMap::new();
    for spec in list.trim().strip_suffix('}')?.split(',') {
        let spec = spec.trim();
        if spec.is_empty() {
            continue;
        }
        let words: Vec<_> = spec
            .strip_prefix("type ")
            .unwrap_or(spec)
            .split_whitespace()
            .collect();
        let local = match words.as_slice() {
            [symbol] => *symbol,
            [_, "as", alias] => *alias,
            _ => return None,
        };
        if !identifier(local) || names.insert(local, spec).is_some() {
            return None;
        }
    }
    Some(NamedImport {
        prefix: captures.get(1)?.as_str(),
        default: (!default.is_empty()).then_some(default),
        names,
        module,
        tail: from,
        newline: &line[text.len()..],
    })
}

fn merge_js_imports(text: &str, modules: &BTreeSet<String>) -> String {
    let lines: Vec<_> = text.split_inclusive('\n').collect();
    let mut groups = BTreeMap::<&str, Vec<(usize, NamedImport<'_>)>>::new();
    for (index, line) in lines.iter().enumerate() {
        if let Some(import) = js_named_import(line)
            && modules.contains(import.module)
        {
            groups
                .entry(import.module)
                .or_default()
                .push((index, import));
        }
    }
    let mut replacements = BTreeMap::new();
    for group in groups.into_values().filter(|group| group.len() > 1) {
        let (first_index, first) = &group[0];
        let defaults: BTreeSet<_> = group
            .iter()
            .filter_map(|(_, import)| import.default)
            .collect();
        if defaults.len() > 1 {
            continue;
        }
        let mut names = BTreeMap::new();
        let mut collision = false;
        for (_, import) in &group {
            for (local, spec) in &import.names {
                if names
                    .insert(*local, *spec)
                    .is_some_and(|prior| prior != *spec)
                    || defaults.contains(local)
                {
                    collision = true;
                }
            }
        }
        if collision {
            continue;
        }
        let names = names.into_values().collect::<Vec<_>>().join(", ");
        let default = defaults
            .into_iter()
            .next()
            .map_or_else(String::new, |value| format!("{value}, "));
        replacements.insert(
            *first_index,
            format!(
                "{}{default}{{ {names} }}{}{}",
                first.prefix, first.tail, first.newline
            ),
        );
        for (index, _) in &group[1..] {
            replacements.insert(*index, String::new());
        }
    }
    lines
        .iter()
        .enumerate()
        .map(|(index, line)| replacements.get(&index).map_or(*line, String::as_str))
        .collect()
}

fn comment_span(language: Language, lines: &[&str], start: usize) -> Option<usize> {
    let first = lines[start].trim();
    if first.starts_with("/*") {
        let end = start + lines[start..].iter().position(|line| line.contains("*/"))?;
        if !lines[end].trim().ends_with("*/")
            || lines[start..=end].iter().any(|line| directive(line))
        {
            return None;
        }
        return Some(end + 1);
    }
    if !removable_comment(language, lines[start]) {
        return None;
    }
    let indent = lines[start].len() - lines[start].trim_start().len();
    let span = lines[start..]
        .iter()
        .take_while(|line| {
            let text = line.trim_start();
            line.len() - text.len() == indent && removable_comment(language, line)
        })
        .count();
    Some(start + span)
}

fn removable_comment(language: Language, text: &str) -> bool {
    let text = text.trim();
    let prefix = match language {
        Language::Python | Language::Php | Language::Ruby => "#",
        _ => "//",
    };
    text.starts_with(prefix) && !directive(text)
}

fn directive(text: &str) -> bool {
    let text = text.trim().to_ascii_lowercase();
    ["#!", "///", "//!"]
        .iter()
        .any(|prefix| text.starts_with(prefix))
        || crate::scan::contains_ignore_marker(&text)
        || [
            "eslint-",
            "prettier-",
            "biome-ignore",
            "noqa",
            "type: ignore",
            "@",
            "copyright",
            "license",
            "spdx-license-identifier",
        ]
        .iter()
        .any(|marker| text.contains(marker))
}

fn remove_console(lines: &[&str], index: usize) -> Option<String> {
    let line = lines[index];
    let log = CONSOLE.find(line)?;
    let content = line.trim();
    if !(content.ends_with(");") || content.ends_with(')')) {
        return None;
    }
    if IMPORTANT.is_match(content) {
        let indent = &line[..line.len() - line.trim_start().len()];
        return Some(format!("{indent}console.error({}", &line[log.end()..]));
    }
    let previous = lines[..index]
        .iter()
        .rev()
        .map(|line| line.trim())
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let next = lines[index + 1..]
        .iter()
        .map(|line| line.trim())
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if previous.ends_with('{') && next.starts_with('}') {
        return None;
    }
    Some(String::new())
}
