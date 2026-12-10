use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;

static RHS_START: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\.innerHTML\s*=\s*").unwrap());
static SANITIZED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:escapeHtml|escapeHTML|sanitizeHtml|sanitizeHTML|DOMPurify\.sanitize)\s*\([^;\n]*\)$",
    )
    .unwrap()
});
static STATIC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^(?:"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\$])*`)$"#).unwrap()
});
static SIMPLE_TERNARY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"^\s*[^?]+\?\s*(?:"[^"]*"|'[^']*'|`[^`$]*`)\s*:\s*(?:"[^"]*"|'[^']*'|`[^`$]*`)\s*$"#,
    )
    .unwrap()
});
static NUMBER_CALL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:Math\.\w+|Number|parseInt|parseFloat)\s*\(").unwrap());
static NUMERIC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[-+]?\d+(?:\.\d+)?|[A-Za-z_$][\w$]*(?:\.[A-Za-z_$][\w$]*)*(?:\s*\|\|\s*[-+]?\d+(?:\.\d+)?)?)$").unwrap()
});
static NUMERIC_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|\.)(?:count|length|size|width|height|top|right|bottom|left|duration|elapsed|timestamp|time|ms|port|pid|attempt|attempts|index|total|x|y)$|(?:count|length|size|width|height|duration|elapsed|timestamp|time|port|pid|attempt|index|total)$").unwrap()
});
static IDENTIFIER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z_$][\w$]*$").unwrap());
static FORMAT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:format[A-Z]\w*|fmt[A-Z]?\w*)\s*\((.*)\)$").unwrap());
static DECLARATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:const|let|var)\s+([A-Za-z_$][\w$]*)\s*=\s*(.+?)\s*;?$").unwrap()
});
static ASSIGNMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([A-Za-z_$][\w$]*)\s*(\+?=)\s*(.+?)\s*;?$").unwrap());
static MAP_JOIN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_$][\w$.]*\.map\(\s*[A-Za-z_$][\w$]*\s*=>\s*`").unwrap());
static MAP_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^\s*\)\.join\(\s*(?:""|'')\s*\)"#).unwrap());
static INTERPOLATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\$\{\s*([^}]+?)\s*\}").unwrap());

fn closed_quote(text: &str, delimiter: char) -> Option<usize> {
    let mut escaped = false;
    for (index, ch) in text.char_indices().skip(1) {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == delimiter {
            return Some(index);
        }
        if ch == '\n' && delimiter != '`' {
            return None;
        }
    }
    None
}

fn qualified_number(text: &str) -> bool {
    NUMBER_CALL.is_match(text)
        || NUMERIC.is_match(text)
            && (text.bytes().any(|byte| byte.is_ascii_digit()) || NUMERIC_NAME.is_match(text))
}

fn safe_template(text: &str, known: &BTreeSet<&str>, depth: usize) -> bool {
    INTERPOLATION
        .captures_iter(text)
        .all(|item| safe_expression(&item[1], known, depth + 1))
}

fn ternary(text: &str) -> Option<(&str, &str)> {
    let mut depth = 0usize;
    let mut quote = None;
    let mut question = None;
    let mut escaped = false;
    for (index, ch) in text.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if let Some(delimiter) = quote {
            if ch == delimiter {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' | '`' => quote = Some(ch),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            '?' if depth == 0 && question.is_none() => question = Some(index),
            ':' if depth == 0 && question.is_some() => {
                return Some((&text[question? + 1..index], &text[index + 1..]));
            }
            _ => {}
        }
    }
    None
}

fn safe_expression(expr: &str, known: &BTreeSet<&str>, depth: usize) -> bool {
    if depth > 16 {
        return false;
    }
    let text = expr.trim();
    if STATIC.is_match(text)
        || SANITIZED.is_match(text)
        || SIMPLE_TERNARY.is_match(text)
        || qualified_number(text)
        || IDENTIFIER.is_match(text) && known.contains(text)
    {
        return true;
    }
    if text.starts_with('`') && text.len() > 1 && text.ends_with('`') {
        return safe_template(&text[1..text.len() - 1], known, depth);
    }
    if let Some((yes, no)) = ternary(text)
        && safe_expression(yes, known, depth + 1)
        && safe_expression(no, known, depth + 1)
    {
        return true;
    }
    if let Some(call) = FORMAT.captures(text) {
        return call[1]
            .split(',')
            .map(str::trim)
            .filter(|arg| !arg.is_empty())
            .all(|arg| qualified_number(arg) || IDENTIFIER.is_match(arg) && known.contains(arg));
    }
    false
}

fn safe_names(prefix: &str) -> BTreeSet<&str> {
    let mut names = BTreeSet::new();
    for line in prefix.lines().map(str::trim) {
        if let Some(declaration) = DECLARATION.captures(line) {
            let name = declaration.get(1).map_or("", |name| name.as_str());
            if safe_expression(&declaration[2], &names, 0) {
                names.insert(name);
            } else {
                names.remove(name);
            }
        } else if let Some(assignment) = ASSIGNMENT.captures(line) {
            let name = assignment.get(1).map_or("", |name| name.as_str());
            if (&assignment[2] == "=" || names.contains(name))
                && safe_expression(&assignment[3], &names, 0)
            {
                names.insert(name);
            } else {
                names.remove(name);
            }
        }
    }
    names
}

fn first_statement(line: &str) -> &str {
    let mut pos = 0;
    while let Some(ch) = line[pos..].chars().next() {
        if ch == ';' {
            return line[..pos].trim();
        }
        if matches!(ch, '"' | '\'' | '`')
            && let Some(end) = closed_quote(&line[pos..], ch)
        {
            pos += end;
        }
        pos += ch.len_utf8();
    }
    line.trim()
}

fn end_of_assignment(text: &str) -> bool {
    let prefix = text.trim_start_matches([' ', '\t', '\r']);
    prefix.is_empty() || prefix.starts_with([';', '\n'])
}

pub(super) fn safe_assignment(content: &str, index: usize) -> bool {
    let input = &content[index..];
    let Some(syntax) = RHS_START.find(input) else {
        return false;
    };
    let rhs = &input[syntax.end()..];
    let mut from = index.saturating_sub(8000);
    while !content.is_char_boundary(from) {
        from += 1;
    }
    let known = safe_names(&content[from..index]);
    let line = first_statement(rhs.lines().next().unwrap_or(""));
    if safe_expression(line, &known, 0) {
        return true;
    }
    if let Some(head) = MAP_JOIN.find(rhs) {
        let template = &rhs[head.end() - 1..];
        if let Some(end) = closed_quote(template, '`')
            && MAP_SUFFIX.is_match(&template[end + 1..])
        {
            return safe_template(&template[1..end], &known, 0);
        }
    }
    let Some(first) = rhs
        .chars()
        .next()
        .filter(|ch| matches!(ch, '"' | '\'' | '`'))
    else {
        return false;
    };
    let Some(end) = closed_quote(rhs, first) else {
        return false;
    };
    end_of_assignment(&rhs[end + 1..]) && (first != '`' || safe_template(&rhs[1..end], &known, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_constant_html_and_encoders_from_unknown_inputs() {
        for assignment in [
            ".innerHTML = '';",
            ".innerHTML = '<strong>Hello</strong>';",
            ".innerHTML = DOMPurify.sanitize(content);",
            ".innerHTML = `<strong>${total}</strong>`;",
        ] {
            assert!(safe_assignment(assignment, 0), "{assignment}");
        }
        assert!(!safe_assignment(".innerHTML = content;", 0));
        assert!(!safe_assignment(
            ".innerHTML = `<strong>${content}</strong>`;",
            0
        ));
    }
}
