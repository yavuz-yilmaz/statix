use std::borrow::Cow;
use std::sync::{LazyLock, OnceLock};

use regex::Regex;

use super::{finding, initializers};
use crate::engines::tools::mask_source;
use crate::model::{Diagnostic, Language, SourceFile};

static EXEMPT_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)(?:^|/)(?:tests?|specs?|__tests__|__spec__|migrations?|migrate|__fixtures__|__snapshots__|__mocks__|fixtures?|snapshots?|seeds?|stubs?|generated|gen|build|dist|out|target|coverage|node_modules|vendor|\.next|\.nuxt|\.svelte-kit)/",
).unwrap()
});
static EXEMPT_FILE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?:^|[/.])(?:test_[\w-]+\.(?:py|rb)|[\w-]+_(?:test|spec)\.(?:py|rb|go|rs)|[\w-]+\.(?:test|spec)\.(?:[jt]sx?|mjs|cjs)|conftest\.py|[A-Z]\w*Tests?\.(?:java|cs|php))$",
).unwrap()
});
static PYTHON_FLOW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:if|for|while|with|try|except|else|elif|finally|def|class)\b").unwrap()
});
static BRACE_CONTROL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:else|try|finally|do)$").unwrap());
static ARROW_BODY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"=>\s*\{").unwrap());
static NEW_STATEMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:export\s+)?(?:const|let|var|function|class)\s").unwrap());
static STATEMENT_KEYWORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"^(?:return|if|for|while|switch|do|else|throw|delete|new|break|continue|goto|try|catch|sizeof|typeid|static_assert|decltype|case)\b",
).unwrap()
});

const JS: &[Language] = &[Language::JavaScript, Language::TypeScript];

static FUNCTIONS: LazyLock<Vec<FunctionPattern>> = LazyLock::new(|| {
    [
        (r"^\s*(?:export\s+)?(?:async\s+)?function\s+(\w+)\s*\(([^)]*)\)", JS, FunctionKind::Brace),
        (r"^\s*(?:export\s+)?const\s+(\w+)\s*=\s*(?:async\s+)?\(([^)]*)\)\s*(?:=>|:\s*\w)", JS, FunctionKind::Arrow),
        (r"^\s*(?:async\s+)?def\s+(\w+)\s*\(", &[Language::Python], FunctionKind::Python),
        (r"^\s*func\s+(?:\([^)]*\)\s+)?(\w+)\s*\(([^)]*)\)", &[Language::Go], FunctionKind::Brace),
        (r"^\s*fn\s+(\w+)\s*\(([^)]*)\)", &[Language::Rust], FunctionKind::Brace),
        (r"^\s*(?:public|private|protected)?\s*(?:static\s+)?\w+\s+(\w+)\s*\(([^)]*)\)",
            &[Language::Java, Language::Php, Language::CSharp, Language::Cpp], FunctionKind::CDeclaration),
        (r"^\s*(?:\[[^\]]*\]\s*)*(?:(?:public|private|protected|internal|static|async|virtual|override|sealed|abstract|extern|unsafe|new|partial|readonly)\s+)+[^()=;{]*?(\w+)\s*\(([^)]*)\)",
            &[Language::CSharp], FunctionKind::CDeclaration),
        (r"^\s*(?:[\w:<>,*&\[\]]+\s+)*?(\w+::~?\w+)\s*\(([^)]*)\)", &[Language::Cpp], FunctionKind::CDeclaration),
        (r"^\s*(?:explicit\s+|constexpr\s+|inline\s+|virtual\s+)*(~?\w+)\s*\(([^)]*)\)\s*(?:const\b|noexcept\b|override\b|final\b|\s)*(?::|\{|$)",
            &[Language::Cpp], FunctionKind::CppMember),
    ]
    .into_iter()
    .map(|(regex, languages, kind)| FunctionPattern { regex, compiled: OnceLock::new(), languages, kind })
    .collect()
});

struct FunctionPattern {
    regex: &'static str,
    compiled: OnceLock<Regex>,
    languages: &'static [Language],
    kind: FunctionKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FunctionKind {
    Brace,
    Arrow,
    Python,
    CDeclaration,
    CppMember,
}

pub(super) struct Limits {
    pub max_function_loc: usize,
    pub max_file_loc: usize,
    pub max_nesting: usize,
    pub max_params: usize,
}

struct Function {
    name: String,
    line: usize,
    lines: usize,
    effective_lines: usize,
    nesting: usize,
    params: usize,
}

fn threshold(limit: usize) -> usize {
    // Keep the binary64 arithmetic used by upstream so boundaries and messages agree.
    (limit as f64 * 1.1).ceil() as usize
}

fn data_file(source: &str) -> bool {
    let (mut data, mut total) = (0, 0);
    for line in source
        .lines()
        .map(str::trim_start)
        .filter(|line| !line.is_empty())
    {
        total += 1;
        data += usize::from(line.starts_with(['{', '}', '[', ']', '"', '\'']));
    }
    data * 5 > total * 4
}

pub(super) fn check(file: &SourceFile, limit: Limits, findings: &mut Vec<Diagnostic>) {
    if EXEMPT_PATH.is_match(&file.path) || EXEMPT_FILE.is_match(&file.path) {
        return;
    }
    let lower = file.path.to_ascii_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or_default();
    let jsx = matches!(ext, "tsx" | "jsx");
    let file_limit = match file.language {
        Language::Rust | Language::Cpp => limit.max_file_loc.saturating_mul(5).div_ceil(2),
        Language::Go => limit.max_file_loc.saturating_mul(3).div_ceil(2),
        _ if jsx => limit.max_file_loc.saturating_mul(3).div_ceil(2),
        _ => limit.max_file_loc,
    };
    let lines = file.text.split('\n').count();
    let file_trigger = threshold(file_limit);
    if lines > file_trigger && !lower.ends_with(".d.ts") && !data_file(&file.text) {
        let help = match file.language {
            Language::Cpp => {
                "Split this C++ file into a component using the component-as-translation-unit pattern; see docs/cpp-component-pattern.md"
            }
            Language::CSharp => {
                "Consider splitting this file into partial class files or smaller modules"
            }
            _ => "Consider splitting this file into smaller modules",
        };
        findings.push(finding(
            &file.path,
            "complexity/file-too-large",
            0,
            format!("File too large (limit: {file_limit}, flagged above {file_trigger} lines)"),
            help,
            Some(format!("{lines} lines")),
        ));
    }
    if !FUNCTIONS
        .iter()
        .any(|pattern| pattern.languages.contains(&file.language))
    {
        return;
    }
    for function in functions(file, ext) {
        let budget = match file.language {
            Language::Rust => limit.max_function_loc.saturating_mul(3).div_ceil(2),
            _ if jsx
                && function
                    .name
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_uppercase) =>
            {
                limit.max_function_loc.saturating_mul(2)
            }
            _ => limit.max_function_loc,
        };
        let trigger = threshold(budget);
        if function.effective_lines > trigger {
            findings.push(finding(
                &file.path,
                "complexity/function-too-long",
                function.line,
                format!("Function too long (limit: {budget}, flagged above {trigger} lines)"),
                "Consider breaking this function into smaller pieces",
                Some(format!("{} · {} lines", function.name, function.lines)),
            ));
        }
        if function.nesting > limit.max_nesting {
            findings.push(finding(
                &file.path,
                "complexity/deep-nesting",
                function.line,
                format!("Function nested too deeply (max: {})", limit.max_nesting),
                "Consider using early returns or extracting nested logic",
                Some(format!("{} · depth {}", function.name, function.nesting)),
            ));
        }
        if function.params > limit.max_params {
            findings.push(finding(
                &file.path,
                "complexity/too-many-params",
                function.line,
                format!(
                    "Function has too many parameters (max: {})",
                    limit.max_params
                ),
                "Consider using an options object parameter",
                Some(format!("{} · {} params", function.name, function.params)),
            ));
        }
    }
}

fn functions(file: &SourceFile, ext: &str) -> Vec<Function> {
    let lines: Vec<_> = file.text.split('\n').collect();
    let masked = mask_source(&file.text, file.language, true);
    let code: Vec<_> = masked.split('\n').collect();
    let candidates: Vec<_> = FUNCTIONS
        .iter()
        .filter(|pattern| pattern.languages.contains(&file.language))
        .map(|pattern| {
            let regex = pattern
                .compiled
                .get_or_init(|| Regex::new(pattern.regex).unwrap());
            (pattern.kind, regex)
        })
        .collect();
    let mut found = Vec::new();
    for index in 0..lines.len() {
        let signature = if matches!(file.language, Language::CSharp | Language::Cpp) {
            logical_signature(&code, index)
        } else {
            Cow::Borrowed(lines[index])
        };
        if !signature.contains('(') {
            continue;
        }
        for &(kind, regex) in &candidates {
            if kind == FunctionKind::CppMember && matches!(ext, "c" | "h") {
                continue;
            }
            if matches!(kind, FunctionKind::CppMember | FunctionKind::CDeclaration)
                && STATEMENT_KEYWORD.is_match(signature.trim_start())
            {
                continue;
            }
            let Some(matched) = regex.captures(&signature) else {
                continue;
            };
            let name = matched[1].to_owned();
            let raw_params = matched.get(2).map_or("", |group| group.as_str());
            if kind == FunctionKind::Arrow && !block_arrow(&code[index..]) {
                break;
            }
            let (end, nesting, effective, params) = if kind == FunctionKind::Python {
                let (sig_end, params) = python_signature(&code, index);
                let (end, nesting) = python_end(&code, index, sig_end);
                let range = lines.get(sig_end + 1..=end).unwrap_or_default();
                (
                    end,
                    nesting,
                    python_code_lines(range),
                    count_params(&params, true),
                )
            } else {
                let Some((end, nesting)) = brace_end(
                    &code,
                    index,
                    matches!(file.language, Language::Cpp | Language::CSharp),
                ) else {
                    break;
                };
                let body = lines.get(index + 1..end).unwrap_or_default();
                let params = count_params(raw_params, false);
                (
                    end,
                    nesting,
                    (end - index + 1).saturating_sub(template_lines(body)),
                    params,
                )
            };
            found.push(Function {
                name,
                line: index + 1,
                lines: end - index + 1,
                effective_lines: effective,
                nesting,
                params,
            });
            break;
        }
    }
    found
}

fn logical_signature<'a>(lines: &[&'a str], start: usize) -> Cow<'a, str> {
    let first = lines[start];
    let mut depth = paren_delta(first);
    if depth <= 0 {
        return Cow::Borrowed(first);
    }
    let mut combined = first.to_owned();
    for line in lines.iter().skip(start + 1).take(11) {
        combined.push(' ');
        combined.push_str(line);
        depth += paren_delta(line);
        if depth <= 0 || line.contains(';') {
            break;
        }
    }
    Cow::Owned(combined)
}

fn paren_delta(line: &str) -> isize {
    line.bytes()
        .map(|ch| match ch {
            b'(' => 1,
            b')' => -1,
            _ => 0,
        })
        .sum()
}

fn block_arrow(lines: &[&str]) -> bool {
    if ARROW_BODY.is_match(lines[0]) {
        return true;
    }
    for line in lines.iter().skip(1).take(2).map(|line| line.trim()) {
        if line.is_empty() || NEW_STATEMENT.is_match(line) {
            break;
        }
        if ARROW_BODY.is_match(line) || line.starts_with('{') {
            return true;
        }
    }
    false
}

fn brace_end(lines: &[&str], start: usize, allow_initializers: bool) -> Option<(usize, usize)> {
    let mut path = Vec::new();
    let mut flow_depth = 0usize;
    let mut max_depth = 0usize;
    let mut started = false;
    let mut depth: isize = 0;
    let body = if allow_initializers {
        initializers::body_start(lines, start)
    } else {
        None
    };
    let (begin, column) = body.unwrap_or((start, 0));
    for (index, line) in lines.iter().enumerate().skip(begin) {
        let first = if index == begin { column } else { 0 };
        for (byte, ch) in line.char_indices().skip_while(|(byte, _)| *byte < first) {
            if ch == ';' && !started {
                return None;
            }
            if ch == '{' {
                depth += 1;
                if !started && depth == 1 {
                    started = true;
                    path.push(false);
                } else {
                    let before = line[..byte].trim_end();
                    let control = before.ends_with(')')
                        || before.ends_with("=>")
                        || BRACE_CONTROL.is_match(before);
                    path.push(control);
                    flow_depth += usize::from(control);
                    max_depth = max_depth.max(flow_depth);
                }
            } else if ch == '}' {
                depth -= 1;
                flow_depth = flow_depth.saturating_sub(usize::from(path.pop().unwrap_or(false)));
            }
        }
        if started && depth < 1 && index > start {
            return Some((index, max_depth));
        }
    }
    Some((if started { lines.len() - 1 } else { start }, max_depth))
}

fn python_signature(lines: &[&str], start: usize) -> (usize, String) {
    let mut depth = 0;
    let mut started = false;
    let mut params = String::new();
    for (index, line) in lines.iter().enumerate().skip(start) {
        for ch in line.chars() {
            if ch == '(' {
                depth += 1;
                if !started {
                    started = true;
                    continue;
                }
            } else if ch == ')' {
                depth -= 1;
                if depth == 0 {
                    return (index, params);
                }
            }
            if started {
                params.push(ch);
            }
        }
        if started {
            params.push(' ');
        }
    }
    (start, params)
}

fn python_end(lines: &[&str], start: usize, signature_end: usize) -> (usize, usize) {
    let indent = |line: &str| line.len() - line.trim_start().len();
    let base_indent = indent(lines[start]);
    let mut current_end = signature_end;
    let mut control_indents = Vec::new();
    let mut max_depth = 0;
    for (index, line) in lines.iter().enumerate().skip(signature_end + 1) {
        if line.trim().is_empty() {
            current_end = index;
            continue;
        }
        let current_indent = indent(line);
        if current_indent <= base_indent {
            break;
        }
        current_end = index;
        while control_indents
            .last()
            .is_some_and(|last| current_indent <= *last)
        {
            control_indents.pop();
        }
        if PYTHON_FLOW.is_match(line) {
            control_indents.push(current_indent);
            max_depth = max_depth.max(control_indents.len());
        }
    }
    (current_end, max_depth)
}

fn python_code_lines(lines: &[&str]) -> usize {
    let mut docstring: Option<&str> = None;
    let mut code = 0;
    for line in lines.iter().map(|line| line.trim()) {
        if let Some(delimiter) = docstring {
            if line.contains(delimiter) {
                docstring = None;
            }
            continue;
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(delimiter) = ["\"\"\"", "'''"]
            .into_iter()
            .find(|delimiter| line.starts_with(delimiter))
        {
            if !line[3..].contains(delimiter) {
                docstring = Some(delimiter);
            }
            continue;
        }
        code += 1;
    }
    code
}

fn count_params(signature: &str, python: bool) -> usize {
    let trim = signature.trim();
    if trim.is_empty() {
        return 0;
    }
    let mut depth: usize = 0;
    let mut start = 0;
    let mut count = 0;
    let required = |parameter: &str| {
        let parameter = parameter.trim();
        !parameter.is_empty()
            && parameter != "/"
            && !parameter.starts_with('*')
            && !parameter.contains('=')
            && !matches!(
                parameter.split(':').next().unwrap_or("").trim(),
                "self" | "cls"
            )
    };
    for (index, ch) in trim.char_indices() {
        match ch {
            '(' | '[' | '{' => depth += 1,
            '<' if !python => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            '>' if !python => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                if !python || required(&trim[start..index]) {
                    count += 1;
                }
                start = index + ch.len_utf8();
            }
            _ => {}
        }
    }
    count + usize::from(!python || required(&trim[start..]))
}

fn template_lines(lines: &[&str]) -> usize {
    let mut inside = false;
    let mut count = 0;
    for line in lines {
        count += usize::from(inside);
        let mut escaped = false;
        for ch in line.chars() {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '`' {
                inside = !inside;
            }
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_body_counts_code_and_required_parameters() {
        let source = SourceFile {
            path: "worker.py".into(),
            language: Language::Python,
            text: "def f(\n    self, data, flag=True, *args,\n):\n    \"\"\"Docstring.\nEscape.\n    \"\"\"\n    if flag:\n        if data:\n            return data\n\ndef g(a):\n    return a\n".into(),
        };
        let list = functions(&source, "py");
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].params, 1);
        assert_eq!(list[0].effective_lines, 3);
        assert_eq!(list[0].nesting, 2);
    }

    #[test]
    fn size_budgets_retain_upstream_rounding() {
        assert_eq!(threshold(80), 88);
        assert_eq!(threshold(400), 441);
    }

    #[test]
    fn generic_types_do_not_inflate_parameter_count() {
        assert_eq!(
            count_params("IReadOnlyDictionary<string, int> x, (int, int) y", false),
            2
        );
    }
}
