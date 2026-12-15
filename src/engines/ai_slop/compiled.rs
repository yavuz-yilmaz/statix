use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use crate::engines::Context;
use crate::model::{Diagnostic, Language, Severity, SourceFile};

use super::{
    contains_name, finding,
    general::{ERROR_HELP, intentionally_ignored, matching_brace},
    indent, is_non_production,
    lex::Source,
};

mod c_family;

pub(super) fn run(
    source: &Source<'_>,
    context: &Context<'_>,
    go_index: &GoIndex<'_>,
    findings: &mut Vec<Diagnostic>,
) {
    match source.file.language {
        Language::Go => go(source, go_index, findings),
        Language::Rust => rust(source, findings),
        Language::Ruby => ruby(source, findings),
        Language::Java | Language::Scala => jvm(source, findings),
        Language::CSharp | Language::Cpp => c_family::run(source, context, findings),
        _ => {}
    }
}

pub(super) fn test_rust(source: &Source<'_>, findings: &mut Vec<Diagnostic>) {
    macros(source, findings);
}

fn warning(
    source: &Source<'_>,
    out: &mut Vec<Diagnostic>,
    rule: &str,
    line: usize,
    message: impl Into<String>,
    help: impl Into<String>,
) {
    out.push(finding(
        source.file,
        rule,
        Severity::Warning,
        line,
        1,
        message,
        help,
        false,
    ));
}

fn error(source: &Source<'_>, out: &mut Vec<Diagnostic>, line: usize, message: &str) {
    out.push(finding(
        source.file,
        "swallowed-exception",
        Severity::Error,
        line,
        0,
        message,
        ERROR_HELP,
        false,
    ));
}

fn macros(source: &Source<'_>, out: &mut Vec<Diagnostic>) {
    if source
        .file
        .path
        .split('/')
        .any(|part| matches!(part, "examples" | "benches"))
    {
        return;
    }
    for (i, line) in source.structural().split('\n').enumerate() {
        if line.contains('!')
            && let Some(m) = re!(r"\b(todo|unimplemented)\s*!\s*\(").captures(line)
        {
            warning(
                source,
                out,
                "rust-todo-stub",
                i + 1,
                format!(
                    "`{}!()` panics at runtime — almost certainly a stub the agent forgot to fill in.",
                    &m[1]
                ),
                "Implement the missing path or remove it. If the work is genuinely deferred, file a ticket and put the number in a comment next to the macro so it doesn't ship invisibly.",
            );
        }
    }
}

fn rust(source: &Source<'_>, out: &mut Vec<Diagnostic>) {
    macros(source, out);
    if source.file.path.split('/').any(|part| {
        matches!(
            part,
            "examples"
                | "benches"
                | "tests.rs"
                | "testutil.rs"
                | "test_util.rs"
                | "test_utils.rs"
                | "build.rs"
        ) || re!(r"(?:^|[-_])tests?(?:$|[-_])|_(?:tests?|testutil)\.rs$").is_match(part)
    }) {
        return;
    }
    if !source.raw().contains(".unwrap") {
        return;
    }
    let raw: Vec<_> = source.raw().split('\n').collect();
    let test_ranges = rust_test_ranges(&raw);
    let comments = rust_comment_ranges(&raw);
    for (i, line) in raw.iter().enumerate() {
        if !line.contains(".unwrap")
            || line.trim_start().starts_with("//")
            || test_ranges
                .iter()
                .chain(&comments)
                .any(|range| range.contains(&i))
            || !re!(r"\.unwrap\s*\(\s*\)").is_match(line)
            || re!(r"\b(?:writeln|write)\s*!\s*\([^)]*\)\s*\.unwrap\s*\(\s*\)").is_match(line)
            || raw[i.saturating_sub(2)..i]
                .iter()
                .any(|line| line.trim_start().starts_with("//"))
        {
            continue;
        }
        warning(
            source,
            out,
            "rust-non-test-unwrap",
            i + 1,
            "`.unwrap()` in non-test code panics on None/Err. Surfaces as a hard crash for the caller.",
            "Use `?` to propagate, `.expect(\"context\")` if you really mean it (and the message names the invariant), or pattern-match the variant you care about. Reserve raw `.unwrap()` for tests and prototypes.",
        );
    }
}

fn rust_test_ranges(lines: &[&str]) -> Vec<std::ops::RangeInclusive<usize>> {
    let attribute = re!(r"^\s*#\s*\[\s*(?:cfg\s*\(\s*test\s*\)|test|tokio::test)");
    let mut ranges = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if !attribute.is_match(lines[i]) {
            i += 1;
            continue;
        }
        let start = i;
        let mut depth = 0_i32;
        let mut opened = false;
        for (j, line) in lines.iter().enumerate().skip(i) {
            for byte in line.bytes() {
                if byte == b'{' {
                    depth += 1;
                    opened = true;
                } else if byte == b'}' {
                    depth -= 1;
                }
            }
            if opened && depth == 0 {
                ranges.push(start..=j);
                i = j;
                break;
            }
        }
        i += 1;
    }
    ranges
}

fn rust_comment_ranges(lines: &[&str]) -> Vec<std::ops::RangeInclusive<usize>> {
    let mut ranges = Vec::new();
    let mut start = None;
    for (i, line) in lines.iter().enumerate() {
        if let Some(first) = start {
            if line.contains("*/") {
                ranges.push(first..=i);
                start = None;
            }
        } else if line
            .split_once("/*")
            .is_some_and(|(_, tail)| !tail.contains("*/"))
        {
            start = Some(i);
        }
    }
    if let Some(first) = start {
        ranges.push(first..=lines.len() - 1);
    }
    ranges
}

fn go(source: &Source<'_>, index: &GoIndex<'_>, out: &mut Vec<Diagnostic>) {
    let code = source.structural();
    let package = |text| re!(r"(?m)^[ \t]*package\s+(\w+)").captures(text);
    let Some(own) = package(code) else { return };
    let own = &own[1];
    let path = source.file.path.as_str();
    let raw: Vec<_> = source.raw().split('\n').collect();
    let structure: Vec<_> = code.split('\n').collect();
    let check_panic = own != "main"
        && !own.to_ascii_lowercase().ends_with("test")
        && !path.ends_with("_test.go")
        && !path.split('/').any(|part| {
            matches!(
                part.to_ascii_lowercase().as_str(),
                "testdata" | "testutil" | "testutils" | "tstest" | "ethtest" | "v4test" | "testing"
            )
        });
    let mut shadowed = HashSet::new();
    let mut checked_until = 0;
    for (i, line) in structure.iter().enumerate() {
        if check_panic && re!(r"\bpanic\s*\(").is_match(line) {
            let previous = raw[i.saturating_sub(3)..i].iter().rev();
            let intent = previous
                .clone()
                .any(|line| line.trim_start().starts_with("//"));
            let nil_guard = re!(r#"\bpanic\s*\(\s*"[^"]{1,40}"\s*\)"#).is_match(raw[i])
                && previous
                    .clone()
                    .take(2)
                    .find(|line| !line.trim().is_empty())
                    .is_some_and(|line| {
                        re!(r"^\s*if\s+[\w.]+(?:\(\))?\s*==\s*nil\s*\{?\s*$").is_match(line)
                    });
            let recovered = re!(r"^\s*panic\((\w+)\)\s*$")
                .captures(line)
                .is_some_and(|name| {
                    previous
                        .clone()
                        .take_while(|line| {
                            let text = line.trim();
                            text.is_empty()
                                || text.starts_with("//")
                                || text.contains("recover()")
                                || re!(r"^[\w.]+\([^{}=]*\)$").is_match(text)
                        })
                        .any(|line| line.contains("recover()") && contains_name(line, &name[1]))
                });
            if !intent && !nil_guard && !recovered {
                warning(
                    source,
                    out,
                    "go-library-panic",
                    i + 1,
                    format!(
                        "`panic()` in package `{own}` (non-main, non-test). Library code should return errors, not unwind the goroutine."
                    ),
                    "Convert to `return fmt.Errorf(...)` (or a wrapped error) and let the caller decide. Reserve `panic` for genuinely-impossible states (corrupt internal invariants), and mark those with a comment so future readers know it's intentional.",
                );
            }
        }
        if !line.contains(',') || !line.contains('_') {
            continue;
        }
        for m in re!(r"\w+,\s*_\s*:?=\s*(\w+)\(").captures_iter(line) {
            let start = source
                .comments
                .partition_point(|comment| comment.line < i + 1);
            if source.comments[start..]
                .iter()
                .take_while(|comment| comment.line == i + 1)
                .filter(|comment| !comment.block)
                .any(|comment| {
                    re!(r"^//\s*nolint(?::([\w,-]+))?")
                        .captures(comment.raw)
                        .is_some_and(|m| {
                            m.get(1).is_none_or(|names| {
                                names
                                    .as_str()
                                    .split(',')
                                    .any(|name| matches!(name, "errcheck" | "all"))
                            })
                        })
                })
            {
                continue;
            }
            let name = &m[1];
            // Only declarations on previous lines can shadow this call.
            for (j, &declaration) in structure[checked_until..i].iter().enumerate() {
                let declaration = if checked_until + j > 0
                    && let Some(signature) = declaration.strip_prefix("func ")
                {
                    shadowed.clear();
                    signature
                } else {
                    declaration
                };
                if let Some((left, _)) = declaration.split_once(":=") {
                    shadowed.extend(
                        left.split(',')
                            .filter_map(|token| token.split_whitespace().last()),
                    );
                }
                if declaration.contains("var")
                    && let Some(m) = re!(r"\bvar\s+(\w+)\b").captures(declaration)
                {
                    shadowed.insert(m.get(1).expect("variable").as_str());
                }
                if declaration.contains("func")
                    && let Some(m) = re!(r"[(,]\s*(\w+)\s+func\b").captures(declaration)
                {
                    shadowed.insert(m.get(1).expect("parameter").as_str());
                }
            }
            checked_until = i;
            if !shadowed.contains(name) && index.returns_non_error(source, own, name) {
                continue;
            }
            error(source, out, i + 1, "Error return value is being ignored");
        }
    }
}

// Index only directories that actually need a return-type lookup. A scoped
// scan must still resolve functions declared in unchanged sibling files.
pub(super) struct GoIndex<'a> {
    directories: HashMap<&'a str, GoDirectory<'a>>,
}

#[derive(Default)]
struct GoDirectory<'a> {
    files: HashMap<&'a str, &'a SourceFile>,
    packages: OnceLock<HashMap<String, HashMap<String, bool>>>,
}

fn go_directory(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

impl<'a> GoIndex<'a> {
    pub(super) fn new(context: &Context<'a>) -> Self {
        let mut directories = HashMap::<_, GoDirectory>::new();
        for file in context
            .files
            .iter()
            .filter(|file| file.language == Language::Go)
        {
            directories
                .entry(go_directory(&file.path))
                .or_default()
                .files
                .insert(&file.path, file);
        }
        if !directories.is_empty() {
            for file in context.project_files {
                if file.language == Language::Go
                    && let Some(directory) = directories.get_mut(go_directory(&file.path))
                {
                    directory.files.entry(&file.path).or_insert(file);
                }
            }
        }
        Self { directories }
    }

    fn returns_non_error(&self, source: &Source<'_>, package: &str, name: &str) -> bool {
        let directory = &self.directories[go_directory(&source.file.path)];
        let packages = directory.packages.get_or_init(|| {
            let mut packages = HashMap::<String, HashMap<String, bool>>::new();
            for file in directory.files.values() {
                let masked;
                let code = if file.path == source.file.path {
                    source.structural()
                } else {
                    masked = Source::new(file);
                    masked.structural()
                };
                let Some(package) = re!(r"(?m)^package\s+(\w+)").captures(code) else {
                    continue;
                };
                let functions = packages.entry(package[1].to_owned()).or_default();
                for m in re!(r"(?m)^func\s+(\w+)\s*(?:\[[^\]]*\])?\s*\(").captures_iter(code) {
                    let params_open = m.get(0).expect("match").end() - 1;
                    // Every declaration must have a known non-error return type.
                    let safe = go_non_error_result(code, params_open).unwrap_or(false);
                    *functions.entry(m[1].to_owned()).or_insert(true) &= safe;
                }
            }
            packages
        });
        packages
            .get(package)
            .and_then(|functions| functions.get(name))
            .copied()
            .unwrap_or(false)
    }
}

fn go_non_error_result(code: &str, params_open: usize) -> Option<bool> {
    let params_end = matching_delimiter(code, params_open)?;
    let rest = code[params_end + 1..].trim_start();
    let result = if rest.starts_with('(') {
        let end = matching_delimiter(rest, 0)?;
        let params = &rest[1..end];
        let results = split_top_level(params, b',');
        results.last()?.trim()
    } else {
        let (result, _) = rest.split_once('{')?;
        result.trim()
    };
    let result = result
        .split_once(char::is_whitespace)
        .map_or(result, |(left, right)| {
            if matches!(left, "map" | "chan" | "func") {
                result
            } else {
                right.trim()
            }
        });
    Some(re!(r"^(?:bool|string|byte|rune|(?:u?int)(?:8|16|32|64)?|uintptr|float(?:32|64)|complex(?:64|128))$|^(?:\[\d*\]|map\[|chan\b|<-\s*chan\b|func\s*\()").is_match(result))
}

fn closing(byte: u8) -> Option<u8> {
    Some(match byte {
        b'{' => b'}',
        b'(' => b')',
        b'[' => b']',
        _ => return None,
    })
}

pub(super) fn matching_delimiter(text: &str, start: usize) -> Option<usize> {
    let mut stack = Vec::new();
    for (i, &byte) in text.as_bytes()[start..].iter().enumerate() {
        if let Some(closer) = closing(byte) {
            stack.push(closer);
        } else if matches!(byte, b'}' | b')' | b']') {
            if stack.pop() != Some(byte) {
                return None;
            }
            if stack.is_empty() {
                return Some(start + i);
            }
        }
    }
    None
}

fn split_top_level(text: &str, separator: u8) -> Vec<&str> {
    let mut depth = 0_usize;
    let mut start = 0;
    let mut result = Vec::new();
    for (i, byte) in text.bytes().enumerate() {
        if closing(byte).is_some() {
            depth += 1;
        } else if matches!(byte, b'}' | b')' | b']') {
            depth = depth.saturating_sub(1);
        } else if depth == 0 && byte == separator {
            result.push(&text[start..i]);
            start = i + 1;
        }
    }
    result.push(&text[start..]);
    result
}

fn ruby(source: &Source<'_>, out: &mut Vec<Diagnostic>) {
    for m in re!(r"(?m)\brescue(?:\s+\w+)?\s*(?:=>?\s*(\w+))?\s*\n(?:[ \t]*#[^\n]*\n)*[ \t]*nil\b[ \t]*(?:#[^\n]*)?\r?\n\s*(end\b|rescue\b|ensure\b)").captures_iter(source.raw()) {
        if m.get(1).is_some_and(|name| intentionally_ignored(name.as_str())) {
            continue;
        }
        let at = m.get(0).expect("match").start();
        if source.structural().get(at..at + 6) == Some("rescue") {
            error(source, out, source.location(at).0, "Rescue block swallows errors silently");
        }
    }
}

fn jvm(source: &Source<'_>, out: &mut Vec<Diagnostic>) {
    let lang = source.file.language;
    let scala = lang == Language::Scala;
    jvm_imports(source, out, scala);
    let path = &source.file.path;
    let non_production = is_non_production(path)
        || path.contains("src/test/")
        || (scala && re!(r"(?:Spec|Suite|Test|IT)\.(?:scala|sc)$").is_match(path))
        || (!scala && re!(r"(?:Tests?|IT)\.java$").is_match(path));
    let code = source.structural();
    if !scala {
        for m in re!(r"\bcatch\s*\((\w+)\s+(\w+)\)\s*\{\s*\}").captures_iter(code) {
            let full = m.get(0).expect("match");
            let body_open = full.as_str().find('{').expect("open brace") + full.start();
            let body_end = full.end() - 1;
            let raw = source.raw()[body_open + 1..body_end].trim();
            if !intentionally_ignored(&m[2])
                && (raw.is_empty() || (raw.starts_with("//") && raw.lines().count() == 1))
            {
                error(
                    source,
                    out,
                    source.location(full.start()).0,
                    "Empty catch block swallows errors silently",
                );
            }
        }
    }
    if non_production {
        return;
    }
    let main = if scala {
        re!(r"\bdef\s+main\s*\(|@main\b|\bextends\s+(?:App|IOApp)\b")
    } else {
        re!(r"\bpublic\s+static\s+void\s+main\s*\(")
    };
    if !main.is_match(code) {
        let print = if scala {
            re!(
                r"\bprintln\s*\(|\bConsole\s*\.\s*(?:println|print|printf)\s*\(|\bSystem\s*\.\s*(?:out|err)\s*\.\s*(?:println|print|printf|format)\s*\("
            )
        } else {
            re!(r"\bSystem\s*\.\s*(?:out|err)\s*\.\s*(?:println|print|printf|format)\s*\(")
        };
        let (message, help) = if scala {
            (
                "println left in production code",
                "Remove the debugging output or use the project's logger",
            )
        } else {
            (
                "System.out/System.err print left in production code",
                "Remove the debugging print or use the project's logger",
            )
        };
        for (i, line) in code
            .split('\n')
            .enumerate()
            .filter(|(_, line)| print.is_match(line))
        {
            let _ = line;
            warning(source, out, "console-leftover", i + 1, message, help);
        }
    }
    if scala {
        scala_catches(source, out);
    } else {
        for head in re!(r"\bcatch\s*\([^)]*\)\s*\{").find_iter(code) {
            let open = head.end() - 1;
            let Some(close) = matching_brace(code, open) else {
                continue;
            };
            let statements = code[open + 1..close]
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>();
            if !statements.is_empty() && statements.iter().all(|s| re!(r"(?s)^(?:\w+\.printStackTrace\s*\(\s*\)|System\s*\.\s*(?:out|err)\s*\.\s*(?:println|print|printf|format)\s*\(.*\))$").is_match(s)) {
                warning(source, out, "swallowed-exception", source.location(head.start()).0,
                    "Catch block only prints the exception and carries on",
                    "Handle the error, rethrow it (wrapped if needed), or log it through the project's logger with context");
            }
        }
        for m in re!(r"(\w+)\s*\([^()]*(?:\([^()]*\)[^()]*)*\)\s*(throws)\s+([\w.,\s]+?)\s*[{;]")
            .captures_iter(code)
        {
            if matches!(&m[1], "main" | "close" | "call") {
                continue;
            }
            let broad = m[3].split(',').map(str::trim).find(|name| {
                matches!(
                    *name,
                    "Exception" | "Throwable" | "java.lang.Exception" | "java.lang.Throwable"
                )
            });
            if let Some(broad) = broad {
                let position = m.get(2).expect("throws").start();
                warning(
                    source,
                    out,
                    "java-broad-throws",
                    source.location(position).0,
                    format!(
                        "`{}` declares `throws {broad}`, which hides the exceptions callers must handle",
                        &m[1]
                    ),
                    "Declare the specific checked exceptions this method throws, or wrap them in a domain exception",
                );
            }
        }
    }
}

fn jvm_imports(source: &Source<'_>, out: &mut Vec<Diagnostic>, scala: bool) {
    use std::collections::BTreeSet;
    let mut seen = BTreeSet::new();
    let mut names = Vec::new();
    let mut import_lines = BTreeSet::new();
    let import = if scala {
        re!(r"^\s*import\s+(.+?)\s*$")
    } else {
        re!(r"^\s*import\s+(static\s+)?([\w.]+?)(\.\*)?\s*;")
    };
    for (i, line) in source.structural().split('\n').enumerate() {
        let Some(m) = import.captures(line) else {
            if scala && !line.trim().is_empty() {
                seen.clear();
            }
            continue;
        };
        import_lines.insert(i);
        let full = if scala {
            m[1].to_owned()
        } else {
            format!(
                "{}{}{}",
                m.get(1).map_or("", |_| "static "),
                &m[2],
                m.get(3).map_or("", |_| ".*")
            )
        };
        if !seen.insert(full.clone()) {
            warning(
                source,
                out,
                "duplicate-import",
                i + 1,
                format!("Duplicate import of {full}"),
                "Remove the repeated import line",
            );
            continue;
        }
        if scala {
            if !re!(r"^(?:java|javax|jakarta)\.").is_match(&full) || contains_name(&full, "given") {
                continue;
            }
            let selectors = re!(r"\.\{([^}]*)\}\s*$").captures(&full);
            let items = selectors
                .as_ref()
                .map_or_else(|| vec![full.as_str()], |m| m[1].split(',').collect());
            for item in items {
                let name = item
                    .split(['.', '>'])
                    .next_back()
                    .unwrap_or("")
                    .split_whitespace()
                    .last()
                    .unwrap_or("");
                if name != "_" && re!(r"^[A-Za-z_$][\w$]*$").is_match(name) {
                    names.push((i, name.to_owned(), full.clone()));
                }
            }
        } else if m.get(3).is_none() {
            names.push((i, m[2].rsplit('.').next().unwrap_or("").to_owned(), full));
        }
    }
    let body = source
        .structural()
        .split('\n')
        .enumerate()
        .filter_map(|(i, line)| (!import_lines.contains(&i)).then_some(line))
        .collect::<Vec<_>>()
        .join("\n");
    for (i, name, full) in names {
        let java_doc = || {
            source.comments.iter().any(|comment| {
                comment.raw.starts_with("/**")
                    && re!(r"@(?:link|linkplain|see|throws|exception|value)\s+")
                        .is_match(comment.raw)
                    && contains_name(comment.raw, &name)
            })
        };
        let scala_doc = || {
            source
                .comments
                .iter()
                .any(|comment| comment.raw.contains(&format!("[[{name}")))
        };
        if !name.is_empty()
            && !contains_name(&body, &name)
            && !(if scala { scala_doc() } else { java_doc() })
        {
            warning(
                source,
                out,
                "unused-import",
                i + 1,
                format!("Unused import {full}"),
                "Remove the import; nothing in this file references it",
            );
        }
    }
}

fn scala_catches(source: &Source<'_>, out: &mut Vec<Diagnostic>) {
    let code = source.structural();
    for catch in re!(r"\bcatch\b").find_iter(code) {
        let raw = &code[catch.end()..];
        let tail = raw.trim_start();
        let start = catch.end() + raw.len() - tail.len();
        let (start, end) = if tail.starts_with('{') {
            let Some(end) = matching_delimiter(code, start) else {
                continue;
            };
            (start + 1, end)
        } else if re!(r"^case\b").is_match(tail) {
            (
                start,
                scala_indent_end(code, start, source.starts.as_slice()),
            )
        } else {
            continue;
        };
        let text = &code[start..end];
        let mut clauses = Vec::new();
        let mut at = 0;
        while at < text.len() {
            let byte = text.as_bytes()[at];
            if closing(byte).is_some() {
                at = matching_delimiter(text, at).map_or(text.len(), |close| close + 1);
            } else if byte == b'c'
                && (at == 0 || !text.as_bytes()[at - 1].is_ascii_alphanumeric())
                && re!(r"^case\b").is_match(&text[at..])
                && !re!(r"^case\s+(?:class|object)\b").is_match(&text[at..])
            {
                if let Some(arrow) = scala_clause_arrow(text, at + 4) {
                    clauses.push((at, arrow));
                    at = arrow + 2;
                } else {
                    at += 4;
                }
            } else if (byte == b'c' || byte == b'm')
                && re!(r"^(?:catch|match)\s+case\b").is_match(&text[at..])
            {
                let span = re!(r"^(?:catch|match)\s+")
                    .find(&text[at..])
                    .expect("matched");
                at = scala_indent_end(code, start + at + span.end(), source.starts.as_slice())
                    .saturating_sub(start)
                    .min(text.len());
            } else if matches!(byte, b'}' | b')' | b']') {
                break;
            } else {
                at += 1;
            }
        }

        let mut discarded = false;
        for (i, (at, arrow)) in clauses.iter().copied().enumerate() {
            let pattern = &text[at + 4..arrow];
            let body = &text[arrow + 2..clauses.get(i + 1).map_or(text.len(), |entry| entry.0)];
            let body = body.trim().trim_end_matches(';').trim();
            if contains_name(body, "throw") {
                continue;
            }
            let broad = re!(r":\s*([\w.]+)\s*$")
                .captures(pattern)
                .and_then(|m| m.get(1))
                .and_then(|m| m.as_str().rsplit('.').next());
            if let Some(kind @ ("Throwable" | "Exception")) = broad {
                warning(
                    source,
                    out,
                    "scala-broad-catch",
                    source.location(start + at).0,
                    format!("Catch clause handles {kind}, which buries specific failures"),
                    "Match the specific exception types this code can recover from, or rethrow the rest",
                );
            }
            if scala_discarded(body) {
                discarded = true;
            }
        }
        if discarded {
            warning(
                source,
                out,
                "swallowed-exception",
                source.location(catch.start()).0,
                "Catch clause discards an exception and carries on",
                "Handle the error, rethrow it (wrapped if needed), or log it through the project's logger with context",
            );
        }
    }
}

fn scala_clause_arrow(text: &str, mut at: usize) -> Option<usize> {
    while at < text.len() {
        let byte = text.as_bytes()[at];
        if closing(byte).is_some() {
            at = matching_delimiter(text, at)? + 1;
        } else if text.as_bytes()[at..].starts_with(b"=>") {
            return Some(at);
        } else if matches!(byte, b'}' | b')' | b']' | b';') {
            return None;
        } else {
            at += 1;
        }
    }
    None
}

fn scala_indent_end(text: &str, start: usize, starts: &[usize]) -> usize {
    let line_index = starts.partition_point(|offset| *offset <= start) - 1;
    let base_indent = indent(&text[starts[line_index]..]);
    let bytes = text.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        if closing(bytes[i]).is_some() {
            i = matching_delimiter(text, i).map_or(bytes.len(), |close| close + 1);
            continue;
        }
        if bytes[i] == b'\n' {
            let line = text[i + 1..].split('\n').next().unwrap_or("");
            let line_indent = indent(line);
            if !line.trim().is_empty()
                && (line_indent < base_indent
                    || (line_indent == base_indent && !re!(r"^\s*case\b").is_match(line)))
            {
                return i + 1;
            }
        }
        i += 1;
    }
    text.len()
}

fn scala_discarded(mut body: &str) -> bool {
    while matches!(body.as_bytes().first(), Some(b'{' | b'('))
        && matching_delimiter(body, 0) == Some(body.len() - 1)
    {
        body = body[1..body.len() - 1].trim().trim_end_matches(';').trim();
    }
    split_top_level(body, b';').into_iter().flat_map(|statement| split_top_level(statement, b'\n')).map(str::trim).all(|s| {
        s.is_empty() || re!(r"(?s)^(?:[\w.]+\.printStackTrace\s*\(\s*\)|println\s*\(.*\)|Console\s*\.\s*(?:println|print|printf)\s*\(.*\)|System\s*\.\s*(?:out|err)\s*\.\s*(?:println|print|printf|format)\s*\(.*\))$").is_match(s)
    })
}

#[cfg(test)]
mod tests {
    use crate::{
        config::Config,
        engines::Context,
        model::{Language, SourceFile},
    };

    use super::{Source, run};

    fn assert_rules(language: Language, path: &str, body: &str, expected: &[(&str, usize)]) {
        let project = tempfile::tempdir().expect("project");
        let file = SourceFile {
            path: path.into(),
            language,
            text: body.into(),
        };
        let config = Config::default();
        let context = Context {
            root: project.path(),
            config: &config,
            files: std::slice::from_ref(&file),
            test_files: &[],
            project_files: std::slice::from_ref(&file),
            candidates: &[],
            project_candidates: &[],
            full_scan: true,
            jvm_security: false,
        };
        let mut findings = Vec::new();
        run(
            &Source::new(&file),
            &context,
            &super::GoIndex::new(&context),
            &mut findings,
        );
        let mut actual: Vec<_> = findings
            .iter()
            .map(|d| {
                (
                    d.rule.strip_prefix("ai-slop/").expect("rule namespace"),
                    d.line,
                )
            })
            .collect();
        actual.sort_unstable();
        let mut expected = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(actual, expected, "{findings:?}");
    }

    #[test]
    fn go_checks_errors_and_skips_non_error_return_types_and_intentional_panics() {
        assert_rules(
            Language::Go,
            "retry.go",
            r#"package engine
func items() (string, bool) { return "", false }
func read() (string, error) { return "", nil }
func guarded(item *int) {
    if item == nil {
        panic("nil item")
    }
}
func run() {
    a, _ := items()
    b, _ := read()
    c, _ := read() //nolint:errcheck
    panic("failure")
}
"#,
            &[("go-library-panic", 13), ("swallowed-exception", 11)],
        );
    }

    #[test]
    fn go_index_scopes_siblings_and_handles_shadowing_and_conflicting_results() {
        let file = |path: &str, body: &str| SourceFile {
            path: path.into(),
            language: Language::Go,
            text: body.into(),
        };
        let files = [
            file(
                "lib/use.go",
                r#"package engine
func run() {
    a, _ := items()
    items := read
    b, _ := items()
}
func next() {
    c, _ := items()
    d, _ := conflict()
    e, _ := unknown()
    f, _ := read() //nolint:errcheck
}
func callback(items func() (int, error)) {
    g, _ := items()
}
"#,
            ),
            file(
                "lib/items.go",
                "package engine\nfunc items() (int, bool) {}\nfunc conflict() (int, bool) {}",
            ),
            file(
                "lib/other.go",
                "package engine\nfunc conflict() (int, error) {}",
            ),
            file(
                "lib/foreign.go",
                "package foreign\nfunc items() (int, error) {}",
            ),
            file(
                "other/items.go",
                "package engine\nfunc items() (int, error) {}",
            ),
        ];
        let project = tempfile::tempdir().unwrap();
        let context = Context {
            root: project.path(),
            config: &Config::default(),
            files: &files[..1],
            test_files: &[],
            project_files: &files,
            candidates: &[],
            project_candidates: &[],
            full_scan: false,
            jvm_security: false,
        };
        let mut out = Vec::new();
        run(
            &Source::new(&files[0]),
            &context,
            &super::GoIndex::new(&context),
            &mut out,
        );
        assert_eq!(
            out.iter().map(|d| d.line).collect::<Vec<_>>(),
            [5, 9, 10, 14]
        );
    }

    #[test]
    fn rust_handles_test_modules_and_todo_macros() {
        assert_rules(
            Language::Rust,
            "src/lib.rs",
            r#"fn load() {
    parse().unwrap();
    todo!("load");
}
#[cfg(test)]
mod tests {
    fn run() {
        parse().unwrap();
        todo!("finish test");
    }
}
"#,
            &[
                ("rust-non-test-unwrap", 2),
                ("rust-todo-stub", 3),
                ("rust-todo-stub", 9),
            ],
        );
    }

    #[test]
    fn java_and_scala_cover_imports_and_failure_handlers() {
        assert_rules(
            Language::Java,
            "src/main/java/Example.java",
            r#"import java.time.Instant;
import java.time.Instant;
class Example {
    void run() throws Exception {
        try {
            update();
        } catch (Exception caught) {
            caught.printStackTrace();
        }
    }
}
"#,
            &[
                ("duplicate-import", 2),
                ("unused-import", 1),
                ("java-broad-throws", 4),
                ("swallowed-exception", 7),
            ],
        );
        assert_rules(
            Language::Scala,
            "src/main/scala/Example.scala",
            r#"import java.time.Instant
import cats.effect.given
object Example:
  def run(): Unit =
    try load()
    catch
      case _: Exception => ()
"#,
            &[
                ("unused-import", 1),
                ("scala-broad-catch", 7),
                ("swallowed-exception", 6),
            ],
        );
    }

    #[test]
    fn cpp_and_csharp_cover_language_specific_code_patterns() {
        assert_rules(
            Language::Cpp,
            "src/example.hpp",
            r#"using namespace std;
void run() {
    auto number = (int)value;
    delete item;
    auto null = NULL;
    std::cout << number << std::endl;
    throw std::logic_error("not implemented yet");
}
"#,
            &[
                ("cpp-using-namespace-std-in-header", 1),
                ("cpp-c-style-cast", 3),
                ("cpp-manual-delete", 4),
                ("cpp-null-literal", 5),
                ("cpp-endl-in-stream", 6),
                ("cpp-iostream-leftover", 6),
                ("cpp-not-implemented", 7),
            ],
        );
        assert_rules(
            Language::CSharp,
            "src/Worker.cs",
            r#"public class Worker {
    public async void Run() {
        var result = GetTask().Result;
        var found = collection.Count() != 0;
        var value = result!;
        try { Go(); } catch (Exception e) { throw; }
        throw new NotImplementedException();
    }
}
"#,
            &[
                ("csharp-async-void", 2),
                ("csharp-sync-over-async", 3),
                ("csharp-linq-count", 4),
                ("csharp-null-forgiving", 5),
                ("csharp-empty-catch-rethrow", 6),
                ("csharp-not-implemented", 7),
            ],
        );
    }

    #[test]
    fn ruby_recognizes_discarded_handling_instead_of_intentionally_ignored_catches() {
        assert_rules(
            Language::Ruby,
            "lib/job.rb",
            r#"def run
    start
rescue ServerError
    nil
end

def optional
    start
rescue ServerError => ignored
    nil
end
"#,
            &[("swallowed-exception", 3)],
        );
    }
}
