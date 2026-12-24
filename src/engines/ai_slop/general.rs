use crate::model::{Diagnostic, Language, Severity};

use super::{contains_name, finding, is_js, is_non_production, lex::Source};

pub(super) fn run(source: &Source<'_>, out: &mut Vec<Diagnostic>) {
    if source.raw().is_empty() {
        return;
    }
    super::comments::run(source, out);
    unknown_directives(source, out);
    dead_patterns(source, out);
    thin_wrappers(source, out);
    if is_js(source.file.language) {
        js_patterns(source, out);
        js_catches(source, out);
    }
    hardcoded(source, out);
}

pub(super) fn test(source: &Source<'_>, out: &mut Vec<Diagnostic>) {
    unknown_directives(source, out);
    static EXPECT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        let literal =
            r#"(?:true|false|null|undefined|-?\d+(?:\.\d+)?|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*')"#;
        regex::Regex::new(&format!(
            r"\bexpect\s*\(\s*({literal})\s*\)\s*\.\s*toBe\s*\(\s*({literal})\s*\)"
        ))
        .expect("valid expect detector")
    });
    static ASSERT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        let literal =
            r#"(?:true|false|null|undefined|-?\d+(?:\.\d+)?|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*')"#;
        regex::Regex::new(&format!(
            r"\bassert\s*\.\s*(?:equal|strictEqual)\s*\(\s*({literal})\s*,\s*({literal})\s*\)"
        ))
        .expect("valid assert detector")
    });
    for (i, (code, structure)) in source
        .code()
        .split('\n')
        .zip(source.structural().split('\n'))
        .enumerate()
    {
        let trivial = match source.file.language {
            Language::Python => re!(r"^\s*assert\s+True\s*$").is_match(structure),
            Language::TypeScript | Language::JavaScript => {
                [(&*EXPECT, "expect"), (&*ASSERT, "assert")]
                    .into_iter()
                    .any(|(re, method)| {
                        re.captures_iter(code).any(|m| {
                            let head = m.get(0).expect("match").start();
                            structure.get(head..head + method.len()) == Some(method)
                                && equal_literals(&m[1], &m[2])
                        })
                    })
            }
            _ => false,
        };
        if trivial {
            out.push(finding(source.file, "tautological-test", Severity::Warning, i + 1, 1,
                "Tautological test assertion cannot fail",
                "Assert behavior produced by the code under test instead of comparing fixed literals.", false));
        }
    }
}

fn equal_literals(left: &str, right: &str) -> bool {
    if let (Ok(left), Ok(right)) = (left.parse::<f64>(), right.parse::<f64>()) {
        return left.to_bits() == right.to_bits();
    }
    let quoted = |value: &str| matches!(value.as_bytes().first(), Some(b'\'' | b'"'));
    if !quoted(left) || !quoted(right) {
        return left == right;
    }
    let parse = |value: &str| -> Option<Vec<u16>> {
        let mut result = Vec::new();
        let mut chars = value[1..value.len() - 1].chars().peekable();
        while let Some(mut character) = chars.next() {
            if character == '\\' {
                character = chars.next()?;
                match character {
                    'x' | 'u' => {
                        let brace = character == 'u' && chars.peek() == Some(&'{');
                        let digits: String = if brace {
                            chars.next();
                            let digits: String =
                                chars.by_ref().take_while(|&ch| ch != '}').collect();
                            digits
                        } else {
                            let count = if character == 'x' { 2 } else { 4 };
                            let digits: String = chars.by_ref().take(count).collect();
                            if digits.len() != count {
                                return None;
                            }
                            digits
                        };
                        let value = u32::from_str_radix(&digits, 16).ok()?;
                        if !brace && value <= 0xffff {
                            result.push(value as u16);
                            continue;
                        }
                        character = char::from_u32(value)?;
                    }
                    '0' => character = '\0',
                    'b' => character = '\u{8}',
                    'f' => character = '\u{c}',
                    'n' => character = '\n',
                    'r' => character = '\r',
                    't' => character = '\t',
                    'v' => character = '\u{b}',
                    _ => {}
                }
            }
            result.extend_from_slice(character.encode_utf16(&mut [0; 2]));
        }
        Some(result)
    };
    matches!((parse(left), parse(right)), (Some(left), Some(right)) if left == right)
}

#[allow(clippy::too_many_arguments)]
fn emit(
    source: &Source<'_>,
    out: &mut Vec<Diagnostic>,
    line: usize,
    rule: &str,
    severity: Severity,
    message: impl Into<String>,
    help: &str,
    fixable: bool,
) {
    out.push(finding(
        source.file,
        rule,
        severity,
        line,
        0,
        message,
        help,
        fixable,
    ));
}

fn unknown_directives(source: &Source<'_>, out: &mut Vec<Diagnostic>) {
    if !matches!(
        source.file.language,
        Language::JavaScript
            | Language::TypeScript
            | Language::Python
            | Language::Go
            | Language::CSharp
            | Language::Cpp
    ) {
        return;
    }
    for comment in &source.comments {
        if !crate::scan::contains_ignore_marker(comment.raw) {
            continue;
        }
        for (index, line) in comment.raw.split('\n').enumerate() {
            let Some(directive) =
                re!(r"\b(?:statix|slopdetector|aislop)-ignore-([A-Za-z0-9_-]+)\b").captures(line)
            else {
                continue;
            };
            let scope = &directive[1];
            if matches!(scope, "line" | "next-line" | "file") {
                continue;
            }
            let suggest = match scope.to_lowercase().replace(['-', '_'], "").as_str() {
                "line" => Some("line"),
                "nextline" => Some("next-line"),
                "file" => Some("file"),
                _ => None,
            };
            let help = suggest.map_or_else(
                || "Use statix-ignore-next-line, statix-ignore-line, statix-ignore-file, or a bare statix-ignore for the same line.".to_owned(),
                |s| format!("Did you mean \"statix-ignore-{s}\"?"),
            );
            out.push(finding(
                source.file,
                "unknown-directive",
                Severity::Warning,
                comment.line + index,
                1,
                format!("Unrecognized suppression directive: \"{}\"", &directive[0]),
                help,
                false,
            ));
        }
    }
}

fn dead_patterns(source: &Source<'_>, out: &mut Vec<Diagnostic>) {
    let raw: Vec<_> = source.raw().split('\n').collect();
    let code: Vec<_> = source.structural().split('\n').collect();
    let check_unreachable = matches!(source.file.language, Language::CSharp | Language::Cpp);
    for (i, line) in code.iter().enumerate() {
        let trimmed = line.trim();
        let raw_trimmed = raw[i].trim();
        if starts_any(raw_trimmed, &["//", "#", "*", "/*"])
            && re!(r"\b(?:TODO|FIXME|HACK|XXX)\b[:\s]|\b(?:TEMP|PLACEHOLDER|STUB)[:\s]")
                .is_match(raw_trimmed)
            && !re!(
                r"(?i)https?://|#\d+|\bgh-\d+\b|\b[A-Z][A-Z0-9]+-\d+\b|\b(?:issue|ticket|jira)\b"
            )
            .is_match(raw_trimmed)
        {
            emit(
                source,
                out,
                i + 1,
                "todo-stub",
                Severity::Info,
                "Unresolved TODO/FIXME/HACK comment indicates incomplete code",
                "Resolve the TODO or create a tracked issue for it",
                false,
            );
        }
        if trimmed.is_empty() {
            continue;
        }
        if check_unreachable {
            unreachable_at(source, &code, i, out);
        }
        if re!(r"\bif\s*\(\s*(?:false|true|0|1)\s*\)").is_match(trimmed) {
            emit(
                source,
                out,
                i + 1,
                "constant-condition",
                Severity::Warning,
                "Conditional with a constant value — likely debugging leftover",
                "Remove the constant condition or replace with proper logic",
                false,
            );
        }
        if (!trimmed.is_ascii() || trimmed.bytes().any(|b| b.is_ascii_digit()))
            && let Some(name) =
                re!(r"\b(?:const|let|var|function|def|func|fn)\s+(\w+)").captures(trimmed)
            && (re!(r"(?i)(?:helper|util|handler|process|do|handle|execute|perform)_?\d+")
                .is_match(&name[1])
                || re!(r"(?:data|temp|result|value|item|obj|arr|str|num|val)\d+")
                    .is_match(&name[1]))
        {
            emit(
                source,
                out,
                i + 1,
                "generic-naming",
                Severity::Info,
                format!("'{}' uses generic AI-style naming", &name[1]),
                "Use descriptive names that explain what the code does",
                false,
            );
        }
        if is_js(source.file.language)
            && trimmed.contains('}')
            && re!(r"(?:function\s+\w+\s*\([^)]*\)|=>\s*)\s*\{\s*\}\s*;?\s*$").is_match(trimmed)
            && !starts_any(trimmed, &["interface", "type "])
            && !re!(r"^(?:export\s+)?(?:const|let|function)\s+noop\b|^(?:[\w$]+\.)+[\w$]+\s*=\s*(?:function\s*)?\([^)]*\)\s*(?:=>)?\s*\{\s*\}\s*;?$").is_match(trimmed)
        {
            emit(source, out, i + 1, "empty-function", Severity::Info,
                "Empty function body — possible stub or unfinished implementation",
                "Implement the function body or add a comment explaining why it's empty", false);
        }
    }
}

pub(super) fn unreachable_fallback(source: &Source<'_>, out: &mut Vec<Diagnostic>) {
    let code: Vec<_> = source.structural().split('\n').collect();
    for i in 0..code.len() {
        unreachable_at(source, &code, i, out);
    }
}

fn unreachable_at(source: &Source<'_>, code: &[&str], i: usize, out: &mut Vec<Diagnostic>) {
    if code[i].trim_end().ends_with(';')
        && re!(r"^(?:return|throw)\b").is_match(code[i].trim_start())
        && let Some(next) = code.get(i + 1).map(|line| line.trim())
        && !next.is_empty()
        && !starts_any(
            next,
            &[
                "}", "),", ");", "],", "]);", "case ", "default:", "if ", "if(", "else",
            ],
        )
        && (is_js(source.file.language)
            || !re!(r"^#\s*(?:if|ifdef|ifndef|elif|else|endif)\b").is_match(next))
        && !guarded_exit(code, i)
    {
        emit(
            source,
            out,
            i + 2,
            "unreachable-code",
            Severity::Warning,
            super::UNREACHABLE_MESSAGE,
            super::UNREACHABLE_HELP,
            false,
        );
    }
}

fn guarded_exit(lines: &[&str], i: usize) -> bool {
    let mut context = Vec::new();
    for line in lines[..i]
        .iter()
        .rev()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .take(16)
    {
        if line == "else" {
            return true;
        }
        context.push(line);
        if re!(r"^(?:if|else\s+if|for|while|foreach)\b|^}\s*else\s+if\b").is_match(line)
            || line.ends_with(';')
        {
            break;
        }
    }
    context.reverse();
    let context = context.join(" ");
    re!(r"(?:^|[}\s])(?:if|else\s+if|for|while|foreach)\s*\(").is_match(&context)
        && !context.ends_with('{')
}

fn thin_wrappers(source: &Source<'_>, out: &mut Vec<Diagnostic>) {
    let code = source.structural();
    if is_js(source.file.language) && !code.contains("function") && !code.contains("=>") {
        return;
    }
    let patterns = match source.file.language {
        Language::JavaScript | Language::TypeScript => vec![
            re!(
                r"(?:export\s+)?(?:async\s+)?function\s+(\w+)\s*\(([^)]*)\)\s*(?::\s*\w[^{]*)?\{\s*return\s+\w+\(([^)]*)\);\s*\}"
            ),
            re!(
                r"(?:export\s+)?const\s+(\w+)\s*=\s*(?:async\s+)?\(([^)]*)\)\s*(?::\s*\w[^=]*)?\s*=>\s*\w+\(([^)]*)\);"
            ),
        ],
        Language::Python => vec![re!(
            r"(?m)def\s+(\w+)\s*\(([^)]*)\)(?:\s*->[^:]*)?:\s*\n\s+return\s+\w+\(([^)]*)\)\s*$"
        )],
        _ => return,
    };
    for pattern in patterns {
        for m in pattern.captures_iter(code) {
            let text = m.get(0).expect("match");
            let (line, _) = source.location(text.start());
            let name = &m[1];
            let has_decorator = line > 1
                && source.raw()[source.starts[line - 2]..source.starts[line - 1]]
                    .trim_start()
                    .starts_with('@');
            if has_decorator
                || (name.starts_with("__") && name.ends_with("__"))
                || re!(r"^(?:setUp|tearDown|setUpClass|tearDownClass|setUpModule|tearDownModule)$")
                    .is_match(name)
                || (name.starts_with("use") && text.as_str().contains("useContext"))
            {
                continue;
            }
            let params: Vec<_> = m[2]
                .split(',')
                .map(|param| {
                    param
                        .split([':', '='])
                        .next()
                        .unwrap_or("")
                        .trim()
                        .trim_start_matches(['*', '&'])
                })
                .filter(|&p| !matches!(p, "" | "self" | "cls"))
                .collect();
            let args = m[3].trim();
            if !args.is_empty()
                && args
                    .split(',')
                    .map(str::trim)
                    .all(|arg| params.contains(&arg))
            {
                emit(
                    source,
                    out,
                    line,
                    "thin-wrapper",
                    Severity::Warning,
                    format!("Function '{name}' is a thin wrapper that only calls another function"),
                    "Consider calling the inner function directly instead of wrapping it",
                    false,
                );
            }
        }
    }
}

fn js_patterns(source: &Source<'_>, out: &mut Vec<Diagnostic>) {
    let path = source.file.path.as_str();
    if is_non_production(path) {
        return;
    }
    let is_ts = path.ends_with(".ts") || path.ends_with(".tsx");
    let is_cli = re!(r"(?i)(?:^|/)(?:cli|cli[-_.][^/]*|[^/]+[-_]cli)\.[mc]?[jt]sx?$")
        .is_match(path)
        || re!(r"(?i)(?:^|/)(?:logger|logging|log)\.[^/]+$").is_match(path)
        || source.raw().starts_with("#!")
        || re!(r"\b(?:import\.meta\.main|require\.main\s*===\s*module)\b")
            .is_match(source.structural());
    for (i, (with_comments, code)) in source
        .code()
        .split('\n')
        .zip(source.structural().split('\n'))
        .enumerate()
    {
        if !is_cli && code.contains("console.") {
            let console = re!(r"\bconsole\.(log|debug|info|trace|dir|table)\s*\(");
            let tagged = re!(r#"\bconsole\.(?:log|info)\s*\(\s*(?:`|["'])\s*\[[^\]\n]{1,48}\]"#)
                .is_match(with_comments);
            if let Some(m) = console.captures(code)
                && (!matches!(&m[1], "info" | "log")
                    || (!tagged && !re!(r"console\.log\(\s*JSON\.stringify\b").is_match(code)))
            {
                emit(
                    source,
                    out,
                    i + 1,
                    "console-leftover",
                    Severity::Warning,
                    "console.log/debug/info statement left in production code",
                    "Remove debugging console statements or replace with a proper logger",
                    true,
                );
            }
        }
        if !is_ts || !code.contains("as") {
            continue;
        }
        if re!(r"\bas\s+any\b").is_match(code) {
            emit(
                source,
                out,
                i + 1,
                "unsafe-type-assertion",
                Severity::Warning,
                "'as any' bypasses type safety",
                "Use a proper type or a more specific assertion",
                false,
            );
        }
        if re!(r"\bas\s+unknown\s+as\s+").is_match(code)
            && !re!(r"\.query[(<]|result\[0\]|rows\s").is_match(code)
        {
            emit(
                source,
                out,
                i + 1,
                "double-type-assertion",
                Severity::Warning,
                "Double type assertion (as unknown as X) bypasses type checking",
                "Refactor to avoid needing a double assertion. If this is an ORM query return, consider a typed wrapper function",
                false,
            );
        }
    }
    for comment in &source.comments {
        if is_ts && re!(r"^(?://|/\*)\s*@ts-(?:ignore|expect-error)").is_match(comment.raw) {
            emit(
                source,
                out,
                comment.line,
                "ts-directive",
                Severity::Info,
                "@ts-ignore/@ts-expect-error suppresses type checking — review if still needed",
                "Fix the underlying type issue instead of suppressing the error",
                false,
            );
        }
    }
}

pub(super) fn matching_brace(text: &str, open: usize) -> Option<usize> {
    let mut depth = 1;
    for (i, token) in text.as_bytes()[open + 1..].iter().enumerate() {
        match token {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + 1 + i);
                }
            }
            _ => {}
        }
    }
    None
}

pub(super) const ERROR_HELP: &str =
    "Handle errors explicitly: log with context, rethrow, or return an error value";

pub(super) fn intentionally_ignored(name: &str) -> bool {
    matches!(
        name.to_lowercase().as_str(),
        "ignored"
            | "ignore"
            | "tolerated"
            | "expected"
            | "unused"
            | "_"
            | "_e"
            | "_err"
            | "_ex"
            | "_t"
    )
}

fn js_catches(source: &Source<'_>, out: &mut Vec<Diagnostic>) {
    let structure = source.structural();
    for head in re!(r"\bcatch\s*(?:\(\s*([^)]*?)\s*\))?\s*\{").captures_iter(structure) {
        let m = head.get(0).expect("match");
        let open = m.end() - 1;
        let Some(close) = matching_brace(structure, open) else {
            continue;
        };
        let line = source.location(m.start()).0;
        let binding = head.get(1).map_or("", |value| value.as_str().trim());
        let body = source.code()[open + 1..close].trim();
        let raw_body = source.raw()[open + 1..close].trim();
        if !binding.is_empty() && !intentionally_ignored(binding) {
            let swallowed = if body.is_empty()
                && (!raw_body.contains("/*")
                    && raw_body
                        .lines()
                        .filter(|line| !line.trim().is_empty())
                        .count()
                        <= 1)
            {
                Some("Empty catch block swallows errors silently")
            } else if re!(r"^console\.log\([^)]*\);\s*$").is_match(body) {
                Some("Catch block only logs error without proper handling")
            } else {
                None
            };
            if let Some(message) = swallowed {
                emit(
                    source,
                    out,
                    line,
                    "swallowed-exception",
                    Severity::Error,
                    message,
                    ERROR_HELP,
                    false,
                );
            }
        }

        if is_non_production(&source.file.path) {
            continue;
        }
        if !body.is_empty()
            && (binding.is_empty()
                || (re!(r"^[A-Za-z_$][\w$]*$").is_match(binding) && !contains_name(body, binding)))
            && !re!(r"\b(?:throw|return|reject|next|process\.exit|continue|break)\b").is_match(body)
        {
            let is_log = re!(
                r"^(?:console|[\w$]+(?:\.[\w$]+)*)\.(?:log|info|warn|warning|error|debug|trace)\s*\("
            );
            let statements = body
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>();
            if statements.iter().any(|line| is_log.is_match(line))
                && statements.iter().all(|line| {
                    is_log.is_match(line) || re!(r#"^[\w$"'`{\[(),.\s+:\-);]+$"#).is_match(line)
                })
            {
                emit(
                    source,
                    out,
                    line,
                    "silent-recovery",
                    Severity::Warning,
                    "Catch logs without the caught error then continues; the failure cause is lost",
                    "Include the caught error in the log, or rethrow / recover explicitly, so the failure stays diagnosable.",
                    false,
                );
            }
        }
    }
}

fn starts_any(text: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|prefix| text.starts_with(prefix))
}

fn hardcoded(source: &Source<'_>, out: &mut Vec<Diagnostic>) {
    if matches!(source.file.language, Language::CSharp | Language::Cpp)
        || is_non_production(&source.file.path)
        || source
            .file
            .path
            .split('/')
            .any(|part| matches!(part, "migration" | "migrations" | "migrate"))
    {
        return;
    }

    const PUBLIC_HOSTS: &[&str] = &[
        "localhost",
        "127.0.0.1",
        "0.0.0.0",
        "::1",
        "example.com",
        "example.org",
        "example.net",
        "github.com",
        "githubusercontent.com",
        "googleapis.com",
        "accounts.google.com",
        "stripe.com",
        "openai.com",
        "anthropic.com",
        "slack.com",
        "twilio.com",
        "sendgrid.com",
        "mailgun.net",
        "cloudflare.com",
        "discord.com",
        "telegram.org",
        "login.microsoftonline.com",
        "graph.microsoft.com",
        "twitter.com",
        "x.com",
        "twimg.com",
        "t.co",
        "expo.dev",
    ];
    const SOCIAL_HOSTS: &[&str] = &[
        "instagram.com",
        "facebook.com",
        "linkedin.com",
        "youtube.com",
        "youtu.be",
        "tiktok.com",
        "threads.net",
        "bsky.app",
        "reddit.com",
        "medium.com",
        "pinterest.com",
        "mastodon.social",
        "t.me",
        "wa.me",
        "apps.apple.com",
        "play.google.com",
        "chromewebstore.google.com",
        "marketplace.visualstudio.com",
    ];
    let is_host = |host: &str, domains: &[&str]| {
        domains.iter().any(|domain| {
            host == *domain
                || host
                    .strip_suffix(domain)
                    .is_some_and(|pre| pre.ends_with('.'))
        })
    };

    let homebrew = source.file.language == Language::Ruby
        && re!(r#"(?m)^\s*(?:class\s+[A-Z][\w:]*\s*<\s*(?:::)?Formula\b|cask\s+["'][^"'\r\n]+["']\s+do\b)"#).is_match(source.code());
    for (i, line) in source.code().split('\n').enumerate() {
        if !line.contains(['\'', '"', '`'])
            || re!(
                r"(?i)\b(?:process\.env|import\.meta\.env|Deno\.env|os\.environ|getenv|env\s*\()"
            )
            .is_match(line)
        {
            continue;
        }

        let docs = || {
            re!(
                r"(?i)\b(?:docs?|documentation|homepage|repository|bugs|license|readme|source|svgUrl|pageUrl|href|link|install)\b"
            )
        };
        for m in re!(r#"(["'`])(https?://[^"'`\s<>]+)["'`]"#).captures_iter(line) {
            let token = m.get(0).expect("match");
            if token.as_str().as_bytes().last() != m[1].as_bytes().first() {
                continue;
            }
            let url = &m[2];
            if (source.file.language == Language::Python && source.triple_quoted(i))
                || (homebrew
                    && re!(r"^\s*(?:url|mirror)\s*(?:\(\s*)?$").is_match(&line[..token.start()]))
                || (url.contains("${") && line.contains("new URL"))
            {
                continue;
            }
            let url_body = url.split_once("://").map_or("", |(_, body)| body);
            let host = url_body
                .split(['/', '?', '#'])
                .next()
                .unwrap_or("")
                .rsplit('@')
                .next()
                .unwrap_or("")
                .split(':')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if host.is_empty() || host.contains('$') || is_host(&host, PUBLIC_HOSTS) {
                continue;
            }
            let host_without_tld = host
                .rsplit_once('.')
                .map_or(host.as_str(), |(name, _)| name);
            let environmental = re!(r"(?i)(?:^|[.-])(?:app|admin|auth|staging|stage|prod|dev|sandbox|webhook|internal)(?:[.-]|$)").is_match(host_without_tld);
            let outside = format!("{} {}", &line[..token.start()], &line[token.end()..]);
            let has_context = re!(r"(?i)\b(?:api|base[_-]?url|endpoint|host|origin|webhook|callback|redirect|server|service|domain|url)\b|(?:^|[_\s])(?:API|ENDPOINT|WEBHOOK|CALLBACK)(?:_|$)|[a-z](?:Api|Endpoint|Webhook|Callback)\b|(?:api|webhook|callback|endpoint)[A-Z]").is_match(&outside);
            let legal_path = re!(r"(?i)/(?:(?:legal/)?(?:privacy(?:-policy)?|terms(?:-of-(?:service|use))?|tos|cookies?(?:-policy)?|imprint|impressum|eula|legal))/?$").is_match(url);
            if environmental
                || (has_context
                    && !docs().is_match(line)
                    && !legal_path
                    && !is_host(&host, SOCIAL_HOSTS))
            {
                emit(
                    source,
                    out,
                    i + 1,
                    "hardcoded-url",
                    Severity::Warning,
                    "Hardcoded environment URL in production code",
                    "Move deployment-specific URLs to environment variables or a typed config module. Keep only stable documentation/public links inline.",
                    false,
                );
            }
        }
        let mut ids = re!(r#"(["'])([A-Za-z][A-Za-z0-9_-]{15,})["']"#)
            .captures_iter(line)
            .peekable();
        if ids.peek().is_none() || docs().is_match(line)
            || !re!(
                r"(?i)(?:^|[^A-Za-z0-9])(?:api[_-]?key|client[_-]?id|project[_-]?id|org(?:anization)?[_-]?id|workspace[_-]?id|tenant[_-]?id|price[_-]?id|product[_-]?id|customer[_-]?id|subscription[_-]?id|account[_-]?id|app[_-]?id|key|token|secret)(?:$|[^A-Za-z0-9])"
            ).is_match(line)
        {
            continue;
        }
        for m in ids {
            let whole = m.get(0).expect("match");
            if whole.as_str().as_bytes().last() != m[1].as_bytes().first()
                || (line.as_bytes().get(whole.start().wrapping_sub(1)) == Some(&b'[')
                    && line.as_bytes().get(whole.end()) == Some(&b']'))
            {
                continue;
            }
            let value = &m[2];
            if re!(r"(?i)^(?:changeme|replace[_-]?me|your[_-]|example|placeholder|todo)")
                .is_match(value)
                || re!(r"^[A-Z][A-Z0-9]*(?:_[A-Z0-9]+)+$").is_match(value)
            {
                continue;
            }
            let provider = re!(r"(?i)^(?:price|prod|cus|sub|acct|org|app|tenant|workspace|project|client|key|tok|token|sk|pk)_[A-Za-z0-9][A-Za-z0-9_-]{7,}$").is_match(value);
            let uuid = re!(
                r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[1-5][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$"
            )
            .is_match(value);
            let opaque = value.len() >= 24
                && value.bytes().all(|b| b.is_ascii_alphanumeric())
                && value.bytes().any(|b| b.is_ascii_digit())
                && value.bytes().any(|b| b.is_ascii_lowercase())
                && value.bytes().any(|b| b.is_ascii_uppercase());
            if provider || uuid || opaque {
                emit(
                    source,
                    out,
                    i + 1,
                    "hardcoded-id",
                    Severity::Warning,
                    "Hardcoded provider/project ID in production code",
                    "Move provider IDs, tenant IDs, price IDs, and similar deployment-specific identifiers to env/config so agents do not bake one environment into source.",
                    false,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::model::{Language, SourceFile};

    use super::{Source, run, test};

    #[test]
    fn ts_patterns_ignore_literals_and_report_actual_catches_and_casts() {
        let file = SourceFile {
            path: "src/app.ts".into(),
            language: Language::TypeScript,
            text: "const text = 'as any';\nconsole.log(text);\nconst typed = text as any;\ntry { await load(); } catch (error) {}\n// aislop-ignore-nextline\nlet next = 1;\n".into(),
        };
        let mut findings = Vec::new();
        run(&Source::new(&file), &mut findings);
        let mut actual: Vec<_> = findings.iter().map(|d| (d.rule.as_str(), d.line)).collect();
        actual.sort_unstable();
        assert_eq!(
            actual,
            [
                ("ai-slop/console-leftover", 2),
                ("ai-slop/swallowed-exception", 4),
                ("ai-slop/unknown-directive", 5),
                ("ai-slop/unsafe-type-assertion", 3),
            ]
        );
    }

    #[test]
    fn test_rejects_always_passing_assertions_only() {
        let file = SourceFile {
            path: "tests/app.test.ts".into(),
            language: Language::TypeScript,
            text: "expect(1).toBe(1.0);\nassert.equal('ok', \"ok\");\nexpect(value).toBe(1);\nexpect(-0).toBe(0);\n// expect(true).toBe(true);\n".into(),
        };
        let mut findings = Vec::new();
        test(&Source::new(&file), &mut findings);
        assert_eq!(
            findings
                .iter()
                .map(|finding| finding.line)
                .collect::<Vec<_>>(),
            [1, 2]
        );
    }
}
