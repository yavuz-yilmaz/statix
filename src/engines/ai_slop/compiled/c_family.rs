use crate::engines::Context;
use crate::model::{Diagnostic, Language};

use super::super::{
    contains_name,
    general::{intentionally_ignored, matching_brace},
    is_non_production,
    lex::Source,
};
use super::{error, matching_delimiter, warning};

pub(super) fn run(source: &Source<'_>, context: &Context<'_>, out: &mut Vec<Diagnostic>) {
    let csharp = source.file.language == Language::CSharp;
    catches(source, out, csharp);
    if csharp {
        c_sharp(source, context, out);
    } else {
        cpp(source, out);
    }
}

fn catches(source: &Source<'_>, out: &mut Vec<Diagnostic>, csharp: bool) {
    let structure = source.structural();
    let pattern = if csharp {
        re!(r"\bcatch\s*(?:\(([^)]*)\))?\s*(?:when\s*(\([^)]*\))\s*)?\{")
    } else {
        re!(r"\bcatch\s*\(([^)]*)\)\s*\{")
    };
    for m in pattern.captures_iter(structure) {
        let span = m.get(0).expect("match");
        let open = span.end() - 1;
        let Some(close) = matching_brace(structure, open) else {
            continue;
        };
        let line = source.location(span.start()).0;
        let raw_body = source.raw()[open + 1..close].trim();
        let body = structure[open + 1..close].trim();
        let declaration = m.get(1).map_or("", |param| param.as_str());
        let words = declaration.split_whitespace().collect::<Vec<_>>();
        let binding = if words.len() >= 2 {
            words.last().copied().unwrap_or("")
        } else {
            ""
        };
        if raw_body.is_empty() && !intentionally_ignored(binding) {
            error(
                source,
                out,
                line,
                "Empty catch block swallows errors silently",
            );
        }
        if !csharp {
            continue;
        }
        if re!(r"^throw\s*;\s*$").is_match(body) {
            warning(
                source,
                out,
                "csharp-empty-catch-rethrow",
                line,
                "`catch (...) { throw; }` catches and immediately rethrows - it does nothing but add noise.",
                "Remove the try/catch if you're not handling the exception; use `finally` for cleanup, or `throw new ...(..., ex)` to add context.",
            );
            continue;
        }
        if m.get(2).is_none()
            && !body.is_empty()
            && matches!(
                words.first(),
                Some(&"Exception") | Some(&"System.Exception")
            )
            && (binding.is_empty() || !contains_name(body, binding))
        {
            warning(
                source,
                out,
                "csharp-broad-catch",
                line,
                "`catch (Exception)` catches everything and drops the failure - the specific problems you didn't plan for vanish.",
                "Catch the specific exception type(s) you can handle and let the rest propagate. At a deliberate boundary, log the caught exception (or add a `when` filter) so the failure stays diagnosable instead of disappearing.",
            );
        }
    }
}

fn cpp(source: &Source<'_>, out: &mut Vec<Diagnostic>) {
    let path = source.file.path.to_ascii_lowercase();
    let extension = path.rsplit('.').next().unwrap_or("");
    let header = matches!(extension, "h" | "hh" | "hpp" | "hxx");
    let cpp_only = !matches!(extension, "c" | "h");
    let has_main = re!(r"\bint\s+main\s*\(").is_match(source.structural());
    for (i, (code, raw)) in source
        .structural()
        .split('\n')
        .zip(source.code().split('\n'))
        .enumerate()
    {
        let emit = |out: &mut Vec<Diagnostic>, rule, message, help| {
            warning(source, out, rule, i + 1, message, help)
        };
        if re!(r#"(?i)\bthrow\s+std::(?:logic_error|runtime_error)\s*\(\s*"[^"]*not\s+implemented"#)
            .is_match(raw)
            && re!(r#"\bthrow\s+std::(?:logic_error|runtime_error)\s*\(\s*""#).is_match(code)
        {
            emit(
                out,
                "cpp-not-implemented",
                "Stub throws \"not implemented\"",
                "Implement the function or remove the stub before shipping",
            );
        }
        if re!(r#"(?i)\bassert\s*\(\s*(?:false|0)\s*&&\s*"[^"]*not\s+implemented"#).is_match(raw)
            && re!(r#"\bassert\s*\(\s*(?:false|0)\s*&&\s*""#).is_match(code)
        {
            emit(
                out,
                "cpp-not-implemented",
                "Stub asserts \"not implemented\"",
                "Implement the function or remove the stub before shipping",
            );
        }
        if header && re!(r"^\s*using\s+namespace\s+std\s*;").is_match(code) {
            emit(
                out,
                "cpp-using-namespace-std-in-header",
                "`using namespace std;` at header scope leaks into every includer",
                "Qualify names with std:: or move the using-directive into a .cpp",
            );
        }
        if re!(r"\bdelete\s*(?:\[\s*\])?\s+[A-Za-z_][\w:.>-]*").is_match(code) {
            emit(
                out,
                "cpp-manual-delete",
                "Manual delete; prefer a smart pointer or RAII container",
                "Own the resource with std::unique_ptr / std::vector so it frees automatically",
            );
        }
        if !has_main && re!(r"\bstd::c(?:out|err)\b").is_match(code) {
            emit(
                out,
                "cpp-iostream-leftover",
                "std::cout / std::cerr left in library code",
                "Remove debug output or route it through the project's logging facility",
            );
        }
        if !cpp_only {
            continue;
        }
        if re!(r"\(\s*(?:unsigned\s+|signed\s+|const\s+)?(?:int|char|short|long|float|double|bool|size_t|uint\d+_t|int\d+_t)\s*\*?\s*\)\s*[A-Za-z_(]").is_match(code) {
            emit(out, "cpp-c-style-cast", "C-style cast in C++; prefer static_cast / reinterpret_cast", "Use a named C++ cast so the intent and safety of the conversion are explicit");
        }
        if re!(r"\bNULL\b").is_match(code) {
            emit(
                out,
                "cpp-null-literal",
                "NULL used in C++; prefer nullptr",
                "nullptr is type-safe and cannot be mistaken for the integer 0 in overload resolution",
            );
        }
        if re!(r#"^\s*#\s*define\s+[A-Z_]\w*\s+[-'"0-9(]"#).is_match(code) {
            emit(
                out,
                "cpp-define-constant",
                "#define constant in C++; prefer constexpr / const",
                "A constexpr or const has a type, respects scope, and is visible to the debugger",
            );
        }
        if re!(r"<<\s*std::endl\b").is_match(code) {
            emit(
                out,
                "cpp-endl-in-stream",
                "std::endl flushes the stream on every call; prefer '\\n'",
                "Use '\\n' and flush explicitly (std::flush) only where a flush is actually required",
            );
        }
    }
}

fn c_sharp(source: &Source<'_>, context: &Context<'_>, out: &mut Vec<Diagnostic>) {
    let structure = source.structural();
    let raw: Vec<_> = source.raw().split('\n').collect();
    let code: Vec<_> = structure.split('\n').collect();
    let worker = raw
        .iter()
        .any(|line| re!(r"^\s*//\s*(?:statix|slopdetector|aislop)-worker\b").is_match(line));
    let executable = || {
        let mut directory = source.file.path.rsplit_once('/').map_or("", |(dir, _)| dir);
        loop {
            let projects: Vec<_> = context
                .project_candidates
                .iter()
                .filter(|path| {
                    path.ends_with(".csproj")
                        && path.rsplit_once('/').map_or("", |(dir, _)| dir) == directory
                })
                .collect();
            if !projects.is_empty() {
                return projects.iter().any(|path| {
                    let contents = std::fs::read_to_string(context.root.join(path)).unwrap_or_default();
                    re!(r#"(?i)<OutputType>\s*(?:Exe|WinExe)\s*</OutputType>|Sdk\s*=\s*['"][^'"]*Microsoft\.NET\.Sdk\.Web"#).is_match(&contents)
                });
            }
            if directory.is_empty() {
                break;
            }
            directory = directory.rsplit_once('/').map_or("", |(dir, _)| dir);
        }
        false
    };
    let stdout_allowed = worker || executable();
    let mut branch_start: Option<(usize, &str, usize)> = None;
    let mut loop_depths = Vec::new();
    let mut braces = 0_usize;
    let mut pending_loop = false;
    for (i, line) in code.iter().enumerate() {
        let emit = |out: &mut Vec<Diagnostic>, rule, message: &str, help| {
            warning(source, out, rule, i + 1, message, help)
        };
        if re!(r"\bthrow\s+new\s+(?:System\.)?NotImplementedException\s*\(").is_match(line) {
            emit(
                out,
                "csharp-not-implemented",
                "`throw new NotImplementedException()` is almost certainly a stub the agent forgot to fill in.",
                "Implement the method, or if the work is genuinely deferred, file a ticket and reference it in a comment so it doesn't ship invisibly.",
            );
        }
        if let Some(method) = re!(r"\basync\s+void\s+(\w+)\s*\(").captures(line)
            && !re!(r"^(?:On[A-Z]|.*Handler$|.*_\w+$)").is_match(&method[1])
            && !contains_name(line, "EventArgs")
        {
            emit(
                out,
                "csharp-async-void",
                "`async void` can't be awaited and its exceptions crash the process. Use `async Task` unless this is an event handler.",
                "Return `Task` so callers can await and observe exceptions. If it must be `void` (event handler), name it accordingly and guarantee it can't throw.",
            );
        }
        if re!(r"\.(?:Result\b|Wait\s*\(\s*\)|GetAwaiter\s*\(\s*\)\s*\.\s*GetResult\s*\(\s*\))")
            .is_match(line)
            && !raw[i.saturating_sub(2)..i]
                .iter()
                .any(|line| line.trim_start().starts_with("//"))
        {
            emit(
                out,
                "csharp-sync-over-async",
                "Blocking on a Task with `.Result`/`.Wait()`/`.GetAwaiter().GetResult()` risks deadlock and burns a thread.",
                "`await` the task instead. If you genuinely have a completed task and must block, add a short comment naming the invariant so this isn't read as accidental sync-over-async.",
            );
        }
        if raw[i].trim_start().starts_with("///")
            && let Some(summary) = re!(r"(?i)<summary>\s*(.*?)\s*</summary>").captures(raw[i])
        {
            let text = &summary[1];
            if re!(r"(?i)^(?:gets?(?:\s+or\s+sets?)?|sets?|the|a|an)\b[\w\s]*\.?$").is_match(text)
                    && !re!(r"(?i)\b(?:because|since|so that|note|todo|fixme|hack|warn|caveat|important|assumes?|when|unless|must|avoid)\b").is_match(text)
                {
                    emit(out, "csharp-redundant-doc-comment",
                        "XML-doc summary restates the member name without adding information.",
                        "Delete the doc comment, or replace boilerplate (\"Gets or sets the X\") with the *why*: constraints, units, invariants a reader can't infer from the signature.");
                }
        }

        if re!(r"#pragma\s+warning\s+disable\b").is_match(line)
            && !re!(r"#pragma\s+warning\s+restore\b").is_match(line)
        {
            if !raw[i].contains("//")
                && !raw[..i]
                    .iter()
                    .rev()
                    .find(|line| !line.trim().is_empty())
                    .is_some_and(|line| line.trim_start().starts_with("//"))
            {
                emit(
                    out,
                    "csharp-suppressed-warning",
                    "`#pragma warning disable` suppresses the warning without saying why.",
                    "Fix the underlying warning. If suppression is genuinely justified, add a `//` comment naming the reason (and prefer a scoped disable/restore over a file-wide one).",
                );
            }
        } else if re!(r"\bSuppressMessage\s*\(").is_match(line)
            && !re!(r#"(?i)Justification\s*=\s*"([^"]*)""#)
                .captures(raw[i])
                .is_some_and(|m| !re!(r"(?i)^(?:<pending>|pending|todo|)$").is_match(m[1].trim()))
        {
            emit(
                out,
                "csharp-suppressed-warning",
                "`[SuppressMessage]` has no real Justification - it hides the analyzer finding.",
                "Fix the underlying issue, or fill Justification with the actual reason the suppression is safe (not the `<Pending>` placeholder).",
            );
        }

        if re!(r"[\w)\]]!(?:[\s.;,)\]}]|$)").is_match(line) {
            emit(
                out,
                "csharp-null-forgiving",
                "The null-forgiving `!` silences the nullable warning without proving the value is non-null.",
                "Handle the null case (guard, `??`, or throw with context) instead of asserting non-null. Use `!` only when non-null is provable, and say why.",
            );
        }
        if !is_non_production(&source.file.path) {
            if re!(r"\b(?:Debug|Trace)\.(?:Write|WriteLine|WriteIf|WriteLineIf)\s*\(")
                .is_match(line)
            {
                emit(
                    out,
                    "csharp-console-leftover",
                    "Debug/Trace output left in shipped code is usually a leftover.",
                    "Remove the diagnostic write, or route it through the project's logger.",
                );
            }
            if !stdout_allowed
                && !re!(r"\bConsole\.Error\b").is_match(line)
                && re!(r"\bConsole\.(?:Write|WriteLine)\s*\(").is_match(line)
            {
                emit(
                    out,
                    "csharp-console-leftover",
                    "`Console.Write*` in a library writes to stdout - almost always a leftover.",
                    "Remove it or route through the project's logger. Console apps and files marked `// statix-worker` are exempt.",
                );
            }
        }
        if re!(r"\.Count\s*\(\s*\)\s*(?:==|!=|>=|<=|>|<)\s*\b[01]\b|\b[01]\b\s*(?:==|!=|>=|<=|>|<)\s*[A-Za-z_][\w.]*\.Count\s*\(\s*\)").is_match(line) {
            emit(out, "csharp-linq-count",
                "`.Count()` compared to 0/1 walks the whole sequence just to ask whether any element exists.",
                "Use `.Any()` (or `!collection.Any()` for the empty check) instead of `.Count() > 0` / `.Count() == 0`.");
        }
        if let Some(index_loop) = re!(r"\bfor\s*\(\s*(?:int|long|uint|nint|var)\s+(\w+)\s*=\s*0\s*;\s*(\w+)\s*<\s*[A-Za-z_][\w.]*\.(?:Length|Count)\b[^;]*;\s*(\w+)\s*(?:\+\+|\+=\s*1)").captures(line)
            && index_loop[1] == index_loop[2] && index_loop[1] == index_loop[3] {
                let opening = source.starts[i] + index_loop.get(0).expect("match").start();
                let rest = &structure[opening..];
                let end = rest.find('(').and_then(|open| matching_delimiter(rest, open));
                let body = end.map_or("", |end| {
                    let rest = rest[end + 1..].trim_start();
                    if rest.starts_with('{') {
                        matching_brace(rest, 0).map_or(rest, |close| &rest[1..close])
                    } else { rest.split(';').next().unwrap_or("") }
                });
                let subscript = regex::Regex::new(&format!(r"\[\s*{}\s*\]", &index_loop[1])).expect("identifier");
                if !contains_name(&subscript.replace_all(body, ""), &index_loop[1]) {
                    emit(out, "csharp-index-loop", "Index `for` loop over `.Length`/`.Count` is usually clearer as `foreach`.",
                        "Use `foreach (var item in collection)` when you don't need the index. If the index itself is used, ignore this.");
                }
            }
        if let Some(m) = re!(r#"^\s*(?:\}\s*)?(?:else\s+)?if\s*\(\s*([A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*)\s*==\s*(?:"[^"]*"|'[^']*'|[\w.]+)\s*\)"#).captures(line) {
            let name = m.get(1).expect("variable").as_str();
            let continuation = re!(r"\belse\s+if\b").is_match(line);
            if let Some((_, current, count)) = branch_start.as_mut() {
                if continuation && *current == name {
                    *count += 1;
                } else {
                    finish_if(source, out, branch_start.replace((i, name, 1)));
                }
            } else {
                branch_start = Some((i, name, 1));
            }
        }
        if !loop_depths.is_empty()
            && let Some(m) = re!(r#"(\w+)\s*\+=\s*[^;]*""#).captures(line)
        {
            warning(
                source,
                out,
                "csharp-string-concat-in-loop",
                i + 1,
                format!(
                    "`{} += ...` inside a loop reallocates the whole string each iteration (O(n^2)).",
                    &m[1]
                ),
                "Build the result with a `StringBuilder` (append in the loop, `.ToString()` after) instead of `+=` concatenation.",
            );
        }
        if re!(r"\b(?:for|foreach|while)\s*\(|\bdo\b").is_match(line) {
            pending_loop = true;
        }
        for byte in line.bytes() {
            if byte == b'{' {
                braces += 1;
                if pending_loop {
                    loop_depths.push(braces);
                    pending_loop = false;
                }
            } else if byte == b'}' {
                braces = braces.saturating_sub(1);
                loop_depths.retain(|depth| *depth <= braces);
            }
        }
        if pending_loop && line.trim_end().ends_with(';') {
            pending_loop = false;
        }
    }
    finish_if(source, out, branch_start);
}

fn finish_if(source: &Source<'_>, out: &mut Vec<Diagnostic>, branch: Option<(usize, &str, usize)>) {
    if let Some((i, variable, count)) = branch.filter(|(_, _, count)| *count >= 4) {
        warning(
            source,
            out,
            "csharp-if-ladder",
            i + 1,
            format!("{count} repeated if/else-if branches dispatch on `{variable}`."),
            "Use a `switch` (or a lookup/handler map) when each branch compares the same value against a constant.",
        );
    }
}
