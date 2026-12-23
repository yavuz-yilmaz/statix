use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;

use super::finding;
use crate::model::{Diagnostic, SourceFile};

const WINDOW: usize = 10;
const MIN_DISTINCT: usize = 7;

static METHOD_CALL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*\.([A-Za-z_$][\w$]*)\s*\(").unwrap());
static STRING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""[^"]*"|'[^']*'|`[^`]*`"#).unwrap());
static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b\d+(?:\.\d+)?\b").unwrap());
static SVG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"</?(?:svg|path|polyline|line|circle|rect|g)\b|(?:xmlns|viewBox|stroke(?:-width|-linecap|-linejoin)?|fill|fill-opacity|d|points|x1|x2|y1|y2)=",
).unwrap()
});
static SVG_PATH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:^|/)[^/]+(?:_svg|\.svg)\.(?:tsx|jsx|ts|js)$").unwrap());
static DATA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"^\s*(?:[A-Za-z_$][\w$-]*:\s*(?:["'`\[{]|\d|true\b|false\b|null\b)|["'`][^"'`]*["'`],?\s*$|[{}\]],?\s*$|\),?\s*$)"#,
).unwrap()
});
static NEXT_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:statix|slopdetector|aislop)[- ]ignore(?:-next-block|-file)?\b.*\b(?:duplicate-block|code-quality/duplicate-block)\b").unwrap()
});
static IGNORE_FILE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:statix|slopdetector|aislop)[- ]ignore-file\b.*\b(?:duplicate-block|code-quality/duplicate-block)\b")
        .unwrap()
});

fn method(line: &str) -> Option<&str> {
    if !line.trim_start().starts_with('.') {
        return None;
    }
    METHOD_CALL.captures(line)?.get(1).map(|name| name.as_str())
}

pub(super) fn repeated_chains(file: &SourceFile, findings: &mut Vec<Diagnostic>) {
    let lines: Vec<&str> = file.text.split('\n').collect();
    let mut start = 0;
    while start < lines.len() {
        let Some(name) = method(lines[start]) else {
            start += 1;
            continue;
        };
        let mut end = start + 1;
        while end < lines.len() && method(lines[end]) == Some(name) {
            end += 1;
        }
        if end - start >= 5 {
            let normalized = |line: &str| {
                STRING
                    .replace_all(line, "\"L\"")
                    .trim()
                    .trim_end_matches(';')
                    .to_owned()
            };
            // Only a suffix reaching the end of the same-method run can match.
            let last = normalized(lines[end - 1]);
            let mut suffix = end - 1;
            while suffix > start && normalized(lines[suffix - 1]) == last {
                suffix -= 1;
            }
            let count = end - suffix;
            if count >= 5 {
                findings.push(finding(
                    &file.path,
                    "code-quality/repeated-chained-call",
                    suffix + 1,
                    format!("{count} consecutive `.{name}()` calls that differ only in string literals. Extract a data table + loop."),
                    format!("Move the per-call args into an array and call `.{name}()` in a `for` loop. Keeps the registration in one place and lets you document the table once."),
                    None,
                ));
            }
        }
        start = end;
    }
}

fn normalize(line: &str) -> String {
    let strings = STRING.replace_all(line, "\"L\"");
    let numbers = NUMBER.replace_all(&strings, "0");
    let mut cleaned = String::with_capacity(numbers.len());
    for word in numbers.split_whitespace() {
        if !cleaned.is_empty() {
            cleaned.push(' ');
        }
        cleaned.push_str(word);
    }
    cleaned
}

fn trivial(line: &str) -> bool {
    let line = line.trim();
    matches!(line, "" | "{" | "}" | "});" | "},")
        || line.starts_with("//")
        || line.starts_with("/*")
        || line.starts_with('*')
}

fn suppressions(lines: &[&str]) -> Vec<bool> {
    let mut result = vec![false; lines.len()];
    for (index, line) in lines.iter().enumerate() {
        if !line.contains("duplicate-block") || !NEXT_BLOCK.is_match(line) {
            continue;
        }
        let mut depth = 0isize;
        let mut started = false;
        for (next, line) in lines.iter().enumerate().skip(index + 1) {
            result[next] = true;
            let opens = line.bytes().filter(|ch| *ch == b'{').count();
            let closes = line.bytes().filter(|ch| *ch == b'}').count();
            depth += opens as isize - closes as isize;
            started |= opens > 0;
            if started && depth <= 0 {
                break;
            }
        }
    }
    result
}

struct LineFlags {
    empty: bool,
    svg: bool,
    data: bool,
    implementation: bool,
    meaningful: bool,
}

fn distinct(lines: &[usize]) -> usize {
    let mut count = 0;
    for (index, line) in lines.iter().enumerate() {
        if !lines[..index].contains(line) {
            count += 1;
            if count == MIN_DISTINCT {
                break;
            }
        }
    }
    count
}

struct Duplicate {
    prior_start: usize,
    prior_end: usize,
    start: usize,
    end: usize,
}

pub(super) fn duplicate_blocks(file: &SourceFile, findings: &mut Vec<Diagnostic>) {
    if file.path.ends_with(".d.ts")
        || SVG_PATH.is_match(&file.path)
        || (file.text.contains("ignore-file") && IGNORE_FILE.is_match(&file.text))
    {
        return;
    }
    let lines: Vec<_> = file.text.split('\n').collect();
    if lines.len() < 2 * WINDOW {
        return;
    }
    let suppressed = suppressions(&lines);
    let mut interned = HashMap::<String, usize>::new();
    let mut normalized = Vec::with_capacity(lines.len());
    let mut flags = Vec::with_capacity(lines.len());
    for line in &lines {
        let cleaned = normalize(line);
        flags.push(LineFlags {
            empty: line.trim().is_empty(),
            svg: (line.contains('<') || line.contains('=')) && SVG.is_match(line),
            data: DATA.is_match(line),
            implementation: !trivial(line),
            meaningful: !matches!(cleaned.as_str(), "" | "{" | "}"),
        });
        let next_id = interned.len();
        normalized.push(*interned.entry(cleaned).or_insert(next_id));
    }
    let mut found = Vec::<Duplicate>::new();
    let mut seen: HashMap<&[usize], usize> = HashMap::new();
    let mut reported = HashSet::new();
    for (i, window) in flags.windows(WINDOW).enumerate() {
        let key = &normalized[i..i + WINDOW];
        if suppressed[i]
            || window.iter().any(|line| line.empty)
            || window.iter().filter(|line| line.svg).count() >= WINDOW.div_ceil(2)
            || window.iter().filter(|line| line.data).count() >= WINDOW - 1
            || !window.iter().any(|line| line.implementation)
            || window.iter().filter(|line| line.meaningful).count() < WINDOW - 1
            || distinct(key) < MIN_DISTINCT
        {
            continue;
        }
        let start = i + 1;
        let prior = *seen.entry(key).or_insert(start);
        if start - prior < WINDOW || reported.contains(&prior) {
            continue;
        }
        let end = start + WINDOW - 1;
        let prior_end = prior + WINDOW - 1;
        if let Some(last) = found.last_mut()
            && start - last.start < WINDOW
            && (prior as isize - last.prior_start as isize) < WINDOW as isize
        {
            last.prior_end = last.prior_end.max(prior_end);
            last.end = last.end.max(end);
            continue;
        }
        reported.insert(prior);
        found.push(Duplicate {
            prior_start: prior,
            prior_end,
            start,
            end,
        });
    }
    for duplicate in found {
        findings.push(finding(
            &file.path,
            "code-quality/duplicate-block",
            duplicate.start,
            "Duplicate code block — extract a shared helper",
            "Pull the shared logic into a function both sites can call. Keeps one version of the truth and makes future changes one-shot instead of N-shot.",
            Some(format!("{} lines duplicate block at L{}", duplicate.end - duplicate.start + 1, duplicate.prior_start)),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Language;

    #[test]
    fn separate_identical_sequences_with_different_literals_are_reported() {
        let body = (0..12)
            .map(|i| format!("stage_{i}();"))
            .collect::<Vec<_>>()
            .join("\n");
        let file = SourceFile {
            path: "worker.ts".into(),
            language: Language::TypeScript,
            text: format!("{body}\n\n{body}\n"),
        };
        let mut findings = Vec::new();
        duplicate_blocks(&file, &mut findings);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].line, 14);
    }

    #[test]
    fn only_a_matching_suffix_of_a_method_run_is_reported() {
        let file = SourceFile {
            path: "worker.ts".into(),
            language: Language::TypeScript,
            text: ".on('x', first)\n".repeat(6)
                + ".on('y', middle)\n"
                + &".on('z', last)\n".repeat(5)
                + &".off('z', last)\n".repeat(4),
        };
        let mut findings = Vec::new();
        repeated_chains(&file, &mut findings);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].line, 8);
        assert!(findings[0].message.starts_with("5 consecutive"));
    }

    #[test]
    fn repeated_calls_are_grouped_as_one_finding() {
        let file = SourceFile {
            path: "worker.ts".into(),
            language: Language::TypeScript,
            text: [
                "window",
                ".on('a')",
                ".on('b')",
                ".on('c')",
                ".on('d')",
                ".on('e');",
            ]
            .join("\n"),
        };
        let mut findings = Vec::new();
        repeated_chains(&file, &mut findings);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].line, 2);
    }
}
