use crate::model::{Diagnostic, Severity};

use super::{finding, indent, lex::Source};

const EXCEPTION_HELP: &str =
    "Handle errors explicitly: log with context, rethrow, or return an error value";

pub(super) fn run(source: &Source<'_>, out: &mut Vec<Diagnostic>) {
    let raw: Vec<_> = source.raw().split('\n').collect();
    let code: Vec<_> = source.structural().split('\n').collect();
    let path = source.file.path.as_str();
    let name = path.rsplit('/').next().unwrap_or("");
    let allow_print = name.starts_with("test_")
        || name.ends_with("_test.py")
        || name.starts_with("tutorial")
        || matches!(
            name,
            "conftest.py" | "__main__.py" | "manage.py" | "setup.py"
        )
        || path.split('/').any(|part| {
            matches!(
                part,
                "scripts"
                    | "bin"
                    | ".github"
                    | "action"
                    | "docs"
                    | "docs_src"
                    | "examples"
                    | "example"
                    | "tests"
                    | "test"
            )
        })
        || re!(r"^#!.*\bpython[\d.]*\b").is_match(raw[0])
        || raw
            .iter()
            .any(|line| re!(r#"^\s*if\s+__name__\s*==\s*["']__main__["']\s*:"#).is_match(line));

    let dispatch = ladder_counts(
        &raw,
        re!(
            r#"^([ \t]*)(?:if|elif)\s+([A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*)\s*==\s*["'][^"']+["']\s*:"#
        ),
    );
    let isinstance = ladder_counts(
        &code,
        re!(r"^([ \t]*)(?:if|elif)\s+isinstance\s*\(\s*([A-Za-z_]\w*)\s*,\s*[^)]+\)\s*:"),
    );
    let mut exit_indent = None;
    let mut dead_indent = None;
    for (i, line) in code.iter().enumerate() {
        let n = i + 1;
        let trimmed = line.trim();
        let width = indent(line);
        let emit = |out: &mut Vec<Diagnostic>, rule, severity, message: String, help| {
            out.push(finding(
                source.file,
                rule,
                severity,
                n,
                1,
                message,
                help,
                false,
            ));
        };
        if !trimmed.is_empty() && !dead_indent.is_some_and(|depth| width >= depth) {
            dead_indent = None;
            if exit_indent == Some(width) {
                emit(
                    out,
                    "unreachable-code",
                    Severity::Warning,
                    "Statement follows an unconditional exit in the same Python suite.".into(),
                    "Review the unreachable block and move or remove it if appropriate.",
                );
                dead_indent = exit_indent.take();
            } else {
                exit_indent = complete_exit(line).then_some(width);
            }
        }

        if trimmed.starts_with("except")
            && let Some(exception) = re!(r"^[ \t]*except\b([^:\n]*):[ \t]*$").captures(line)
        {
            let handler = exception[1].trim();
            let next_line = raw.get(i + 1).map_or("", |line| line.trim());
            if !source.triple_quoted(i) {
                if (handler.is_empty() || re!(r"^\w+$").is_match(handler))
                    && next_line.starts_with("pass")
                {
                    out.push(finding(
                        source.file,
                        "swallowed-exception",
                        Severity::Error,
                        n,
                        0,
                        "Bare except with pass swallows errors silently",
                        EXCEPTION_HELP,
                        false,
                    ));
                }
                if print_only_body(&code, i, width) {
                    out.push(finding(
                        source.file,
                        "swallowed-exception",
                        Severity::Error,
                        n,
                        0,
                        "Catch block only prints error without proper handling",
                        EXCEPTION_HELP,
                        false,
                    ));
                }
            }

            if handler.is_empty() {
                emit(
                    out, "python-bare-except", Severity::Warning,
                    "Bare `except:` swallows every exception including KeyboardInterrupt and SystemExit.".into(),
                    "Catch the specific exception type you actually expect (`except ValueError:`, `except (KeyError, IndexError):`). If you genuinely want everything, `except BaseException:` plus a re-raise or log makes the intent explicit.",
                );
            }
            if let Some(class) =
                re!(r"^(Exception|BaseException)(?:\s+as\s+\w+)?$").captures(handler)
            {
                let silent = next_line == "pass"
                    || (next_line.starts_with('#')
                        && raw.get(i + 2).is_some_and(|line| line.trim() == "pass"));
                if silent {
                    emit(
                        out,
                        "python-broad-except",
                        Severity::Warning,
                        format!(
                            "`except {}: pass` silently drops every exception. Failures vanish without a trace.",
                            &class[1]
                        ),
                        "Either narrow the exception class (`except ValueError:`), log the error, or re-raise. If you genuinely intend to swallow, add a comment naming the specific failure mode you're handling — auditors will thank you.",
                    );
                }
            }
            if !super::is_non_production(path) && silent_recovery(&raw, &code, i, width, handler) {
                out.push(finding(source.file, "silent-recovery", Severity::Warning, n, 0,
                    "except logs without the caught error then continues; the failure cause is lost",
                    "Include the caught error in the log, or re-raise / recover explicitly, so the failure stays diagnosable.", false));
            }
        }

        if (trimmed.starts_with("def") || trimmed.starts_with("async"))
            && re!(r"^[ \t]*(?:async\s+)?def\s+\w+\s*\(").is_match(line)
        {
            let start = source.starts[i];
            let rest = &source.structural()[start..];
            let signature = signature(rest);
            let default = re!(r"(\w+)\s*(?::\s*[^,)=]+)?\s*=\s*(\[\s*\]|\{\s*\}|set\(\s*\))")
                .captures_iter(signature)
                .find(|m| paren_balance(&signature[..m.get(0).expect("match").start()]) <= 1);
            if let Some(default) = default {
                emit(
                    out,
                    "python-mutable-default",
                    Severity::Warning,
                    format!(
                        "Mutable default argument `{}={}`. The default is shared across all calls — bugs that look like state-leakage.",
                        &default[1], &default[2]
                    ),
                    "Use `None` as the default and create the mutable value inside the body: `def f(items=None): items = items if items is not None else []`. Standard Python idiom; anything else is the AI agent shortcutting.",
                );
            }
        }

        if !allow_print
            && trimmed.starts_with("print")
            && re!(r"^\s*print\s*\(").is_match(line)
            && !re!(r",\s*file\s*=\s*sys\.stderr\s*[,)]").is_match(line)
        {
            emit(
                out,
                "python-print-debug",
                Severity::Warning,
                "`print()` in production code — usually a leftover debug statement.".into(),
                "Use the project's logger (`logging.getLogger(__name__).info(...)`). If this file is genuinely a CLI entry point (typer/click/argparse), it's safe to ignore — but rename to `__main__.py` or move under `scripts/` so the rule skips it next time.",
            );
        }
        if trimmed.starts_with("for") && let Some(loop_match) = re!(r"^\s*for\s+([A-Za-z_]\w*)\s+in\s+range\s*\(\s*len\s*\(\s*([A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*)\s*\)\s*\)\s*:\s*$")
            .captures(line)
        {
            emit(
                out, "python-range-len-loop", Severity::Info,
                format!("`range(len({}))` loop — usually a hand-rolled iteration pattern.", &loop_match[2]),
                "Prefer direct iteration (`for item in items`) or `enumerate(items)` when the index is needed. Keeping index plumbing out of the loop reduces checkpoint-to-checkpoint bloat.",
            );
        }
        if re!(r"\.get\s*\([^)]*,\s*\{\s*\}\s*\)\s*\.get\s*\(").is_match(line) {
            emit(
                out,
                "python-chained-dict-get",
                Severity::Warning,
                "Chained `.get(..., {})` defaults hide missing-data cases.".into(),
                "Normalize the input at the boundary, use a typed object, or split the lookup into explicit steps. Empty-dict fallback chains are a common agent shortcut that becomes brittle as schemas evolve.",
            );
        }
        if let Some((selector, count)) = dispatch[i].filter(|_| !source.triple_quoted(i)) {
            if count >= 4 {
                emit(
                    out,
                    "python-repetitive-dispatch",
                    Severity::Warning,
                    format!("{count} repeated branches dispatch on `{selector}`."),
                    "Use a table, set membership, or handler map when branches share the same shape. SlopCodeBench highlights these selector ladders as code that keeps growing instead of absorbing new cases cleanly.",
                );
            }
        } else if let Some((selector, count)) = isinstance[i]
            && count >= 4
        {
            emit(
                out,
                "python-isinstance-ladder",
                Severity::Warning,
                format!("{count} repeated `isinstance({selector}, ...)` branches."),
                "Prefer a handler map, protocol, or normalized intermediate representation when each type branch has the same role. Repeated type ladders are one of the maintainability smells SCBench-style checks look for.",
            );
        }
    }
}

fn complete_exit(line: &str) -> bool {
    re!(r"^[ \t]+(?:return|raise|break|continue)\b").is_match(line)
        && !line.trim_end().ends_with('\\')
        && line.bytes().fold(0_i32, |depth, b| {
            depth
                + match b {
                    b'(' | b'[' | b'{' => 1,
                    b')' | b']' | b'}' => -1,
                    _ => 0,
                }
        }) == 0
}

fn paren_balance(text: &str) -> i32 {
    text.bytes().fold(0_i32, |depth, b| {
        depth + i32::from(b == b'(') - i32::from(b == b')')
    })
}

fn signature(text: &str) -> &str {
    let mut depth = 0;
    for (at, byte) in text.bytes().enumerate() {
        match byte {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return &text[..=at];
                }
            }
            _ => {}
        }
    }
    text.split('\n').next().unwrap_or("")
}

fn print_only_body(lines: &[&str], start: usize, parent: usize) -> bool {
    let mut saw_print = false;
    let mut depth = 0;
    for line in &lines[start + 1..] {
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        if depth > 0 {
            depth += paren_balance(text);
            continue;
        }
        if indent(line) <= parent {
            break;
        }
        if re!(r"^print\s*\(").is_match(text) {
            saw_print = true;
            depth = paren_balance(text);
        } else if text != "pass" {
            return false;
        }
    }
    saw_print
}

// A branch can only continue at the next significant line at its own
// indentation or shallower. Count from the bottom to reuse every suffix.
fn ladder_counts<'a>(lines: &[&'a str], pattern: &regex::Regex) -> Vec<Option<(&'a str, usize)>> {
    let mut counts = vec![None; lines.len()];
    let mut stack = Vec::<(usize, usize)>::new();
    for (i, &line) in lines.iter().enumerate().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("else") {
            continue;
        }
        let width = indent(line);
        while stack.last().is_some_and(|&(depth, _)| depth > width) {
            stack.pop();
        }
        let next = stack.pop_if(|(depth, _)| *depth == width);
        if (trimmed.starts_with("if") || trimmed.starts_with("elif"))
            && let Some(branch) = pattern.captures(line)
        {
            let selector = branch.get(2).expect("selector").as_str();
            let following = next
                .filter(|&(_, j)| lines[j][..width] == line[..width])
                .and_then(|(_, j)| counts[j])
                .filter(|&(name, _)| name == selector)
                .map_or(0, |(_, count)| count);
            counts[i] = Some((selector, following + 1));
        }
        stack.push((width, i));
    }
    counts
}

fn silent_recovery(raw: &[&str], code: &[&str], at: usize, width: usize, handler: &str) -> bool {
    let mut statements = Vec::new();
    let mut total_depth = 0_i64;
    let mut current = (String::new(), String::new());
    for (&raw, &code) in raw.iter().zip(code).skip(at + 1) {
        if raw.trim().is_empty() {
            continue;
        }
        if indent(raw) <= width {
            break;
        }
        let mut start = 0;
        for (index, byte) in code.bytes().enumerate() {
            match byte {
                b'(' | b'[' | b'{' => total_depth += 1,
                b')' | b']' | b'}' => total_depth = (total_depth - 1).max(0),
                b';' if total_depth == 0 => {
                    append_statement(&mut current, &raw[start..index], &code[start..index]);
                    statements.push(std::mem::take(&mut current));
                    start = index + 1;
                }
                _ => {}
            }
        }
        append_statement(&mut current, &raw[start..], &code[start..]);
        if total_depth == 0 && !raw.ends_with('\\') && !current.0.trim().is_empty() {
            statements.push(std::mem::take(&mut current));
        }
    }
    if !current.1.trim().is_empty() {
        statements.push(current);
    }

    let log_pattern = re!(
        r"^(?:logging|logger|log|self\.log|self\.logger|print)(?:\.(?:debug|info|warning|warn|error|exception|critical))?\s*\("
    );
    let handling = re!(r"^(?:raise\b|return\b|continue\b|break\b|self\.|[\w.]+\s*=)");
    let continuation = re!(r#"^[\w"'(),.\s+:%{}\[\]-]+$"#);
    let binding = re!(r"\bas\s+(\w+)$").captures(handler);
    let mut saw_log = false;
    for (raw, code) in &statements {
        let code = code.trim();
        if code.is_empty() {
            continue;
        }
        let log = log_pattern.is_match(code);
        saw_log |= log;
        if handling.is_match(code)
            || code == "pass"
            || !(log || continuation.is_match(code))
            || python_log_attaches_traceback(code)
            || binding
                .as_ref()
                .is_some_and(|binding| super::contains_name(raw, &binding[1]))
        {
            return false;
        }
    }
    saw_log
}

fn append_statement(pair: &mut (String, String), raw: &str, code: &str) {
    if !pair.0.is_empty() {
        pair.0.push(' ');
        pair.1.push(' ');
    }
    pair.0.push_str(raw.trim());
    pair.1.push_str(code.trim());
}

fn python_log_attaches_traceback(statement: &str) -> bool {
    let capture = re!(r"\.exception\s*\(|\bexc_info\s*=\s*True\b").is_match(statement);
    if !capture {
        return false;
    }
    let Some(open) = statement.find('(') else {
        return true;
    };
    let mut depth = 1;
    let mut top = String::new();
    for byte in statement.as_bytes()[open + 1..].iter().copied() {
        if matches!(byte, b'(' | b'[' | b'{') {
            depth += 1;
        } else if matches!(byte, b')' | b']' | b'}') {
            depth -= 1;
            if depth == 0 {
                break;
            }
        }
        if depth == 1 {
            top.push(byte as char);
        }
    }
    !re!(r"\bexc_info\s*=\s*False\b").is_match(&top)
}

#[cfg(test)]
mod tests {
    use crate::model::{Language, SourceFile};

    use super::{Source, run};

    #[test]
    fn ignores_pattern_text_inside_strings_and_reports_real_python_findings() {
        let file = SourceFile {
            path: "cart.py".into(),
            language: Language::Python,
            text: "DOC = '''\nexcept:\n    pass\nprint('fake')\n'''\ndef f(items=[]):\n    try:\n        return json.loads(items)\n    except Exception:\n        pass\n    return None\n    print('debug')\n".into(),
        };
        let mut findings = Vec::new();
        run(&Source::new(&file), &mut findings);
        let actual: Vec<_> = findings.iter().map(|d| (d.rule.as_str(), d.line)).collect();
        assert_eq!(
            actual,
            [
                ("ai-slop/python-mutable-default", 6),
                ("ai-slop/swallowed-exception", 9),
                ("ai-slop/python-broad-except", 9),
                ("ai-slop/unreachable-code", 12),
                ("ai-slop/python-print-debug", 12),
            ]
        );
    }

    #[test]
    fn ladder_counts_respect_indentation_selectors_and_ignored_lines() {
        let file = SourceFile {
            path: "dispatch.py".into(),
            language: Language::Python,
            text: r#"if x == 'a':
    if x == 'nested': pass
elif x == 'b': pass
# ignored
elif x == 'c': pass
elif x == 'd': pass
elif x == 'e': pass
elif y == 'f': pass
elif x == 'g': pass
if isinstance(y, str): pass
elif isinstance(y, int): pass
elif isinstance(y, float): pass
elif isinstance(y, list): pass
"#
            .into(),
        };
        let mut out = Vec::new();
        run(&Source::new(&file), &mut out);
        assert_eq!(out.iter().map(|d| d.line).collect::<Vec<_>>(), [1, 3, 10]);
        assert!(out[0].message.starts_with("5 repeated"));
        assert!(out[1].message.starts_with("4 repeated"));
        assert_eq!(out[2].rule, "ai-slop/python-isinstance-ladder");
    }

    #[test]
    fn treats_annotated_defaults_and_nested_f_strings_as_one_signature() {
        let file = SourceFile {
            path: "src/mod.py".into(),
            language: Language::Python,
            text: "def wrapped(a=Query(default=[])):\n    return a\n\ndef genuine(a: list[str] = [], desc=f\"{get(\"(\")}\"):\n    return a\n".into(),
        };
        let mut findings = Vec::new();
        run(&Source::new(&file), &mut findings);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].line, 4);
        assert_eq!(findings[0].rule, "ai-slop/python-mutable-default");
    }
}
