use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;

use super::{finding, html};
use crate::engines::Context;
use crate::engines::tools::mask_source;
use crate::model::{Diagnostic, Language, Severity};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scan {
    Tokens,
    PreserveLiterals,
    Global,
    CGlobal,
}

struct Check {
    names: &'static [Language],
    expression: Regex,
    pattern: Scan,
    rule: &'static str,
    message: &'static str,
    help: &'static str,
}

const JS: &[Language] = &[Language::TypeScript, Language::JavaScript];
const SHELL: &[Language] = &[Language::TypeScript, Language::JavaScript, Language::Python];
const EVAL: &[Language] = &[
    Language::TypeScript,
    Language::JavaScript,
    Language::Python,
    Language::Ruby,
    Language::Php,
];
const DAL: &str = r"(?:db|database|knex|client|connection|conn|pool|sql|prisma|trx|tx|sequelize|mongoose|typeorm|postgres|pg|mysql|sqlite|model|orm|datasource)";
const QUERY: &str =
    r"(?:query|execute|exec|raw|\$queryRaw|\$queryRawUnsafe|\$executeRaw|\$executeRawUnsafe)";
const JVM_SQL: &str = r"(?:executeQuery|executeUpdate|executeLargeUpdate|execute|addBatch|prepareStatement|prepareCall|createQuery|createNativeQuery|nativeQuery)";
const JVM_HOOK: &str = r"(?:\.exec\s*\(|new\s+ProcessBuilder\s*\()";
const CS_SQL: &str = r"\b(?:SqlCommand|MySqlCommand|NpgsqlCommand|SqliteCommand|OleDbCommand|OracleCommand|SqlDataAdapter|CommandText|FromSqlRaw|FromSqlRawAsync|ExecuteSqlRaw|ExecuteSqlRawAsync|ExecuteSqlCommand)\b\s*[(=]\s*";
const CS_SHELL: &str = r"(?:\bProcess\.Start\s*\(|\.Arguments\s*=)\s*";
const CS_INTERP: &str = r#"(?:\$@?|@\$)""#;
const CS_CONCAT: &str = r#"@?"[^"]*"\s*\+"#;
const JAVA_CONCAT: &str = r#""[^"]*"\s*\+"#;
const JAVA_FORMAT: &str = r"String\.format\s*\(";
const SCALA_INTERP: &str = r#"(?:s|f|raw)""#;
const SQL_HELP: &str =
    "Use a PreparedStatement with ? parameters, or named parameters in JPA queries";
const JVM_DESER_MSG: &str = "Java deserialization of untrusted data can execute arbitrary code";
const JVM_DESER_HELP: &str =
    "Use a data format such as JSON with explicit types, or an ObjectInputFilter allowlist";

static CHECKS: LazyLock<Vec<Check>> = LazyLock::new(|| {
    [
        check(EVAL, r"\beval\s*\(", Scan::Global, "eval", "Use of eval() is a security risk",
            "Avoid eval — use safer alternatives like JSON.parse, Function constructor, or AST-based approaches"),
        check(JS, r"\bnew\s+Function\s*\(", Scan::Tokens, "new-function", "Use of new Function() is similar to eval and can be a security risk",
            "Avoid dynamic code execution — refactor to use static code paths"),
        check(JS, r"\.innerHTML\s*=", Scan::Tokens, "innerhtml", "Direct innerHTML assignment can lead to XSS",
            "Use textContent, DOM APIs, or a sanitization library instead"),
        check(JS, r"dangerouslySetInnerHTML", Scan::Tokens, "dangerously-set-innerhtml", "dangerouslySetInnerHTML can lead to XSS if not sanitized",
            "Ensure the HTML is sanitized with DOMPurify or similar before rendering"),
        check(&[Language::Python], r"pickle\.loads?\s*\(", Scan::Tokens, "pickle-load",
            "pickle.load can execute arbitrary code — unsafe deserialization", "Use JSON, MessagePack, or other safe serialization formats for untrusted data"),
        check(&[Language::Python], r"\bexec\s*\(", Scan::Global, "python-exec",
            "Use of exec() can execute arbitrary code", "Avoid exec — use safer alternatives"),
        check(SHELL, r"(?:child_process|subprocess|os\.system|exec|spawn)\s*\([^)]*\$\{", Scan::PreserveLiterals,
            "shell-injection", "Possible shell injection — user input in command execution",
            "Use parameterized commands or a safe shell execution library"),
        check(JS, &format!(r"\b{DAL}(?:\.\w+)*\.{QUERY}\s*\(?\s*`[^`]*\$\{{"),
            Scan::PreserveLiterals, "sql-injection", "Possible SQL injection — template literal in query",
            "Use parameterized queries or an ORM instead of string interpolation"),
        check(JS, &format!(r#"\b{DAL}(?:\.\w+)*\.{QUERY}\s*\(\s*["'][^"']*["']\s*\+"#),
            Scan::Tokens, "sql-injection", "Possible SQL injection — string concatenation in query",
            "Use parameterized queries or an ORM instead of string concatenation"),
        check(&[Language::CSharp], &format!("{CS_SQL}{CS_INTERP}"), Scan::Tokens, "sql-injection",
            "Possible SQL injection: interpolated string in query",
            "Use parameterized queries (SqlParameter) or EF Core FromSqlInterpolated/ExecuteSqlInterpolated"),
        check(&[Language::CSharp], &format!("{CS_SQL}{CS_CONCAT}"), Scan::Tokens, "sql-injection",
            "Possible SQL injection: string concatenation in query", "Use parameterized queries (SqlParameter) instead of string concatenation"),
        check(&[Language::CSharp], &format!("{CS_SHELL}{CS_INTERP}"), Scan::Tokens, "shell-injection",
            "Possible command injection: interpolated string in process invocation",
            "Pass arguments as a ProcessStartInfo.ArgumentList collection, not an interpolated command string"),
        check(&[Language::CSharp], &format!("{CS_SHELL}{CS_CONCAT}"), Scan::Tokens, "shell-injection",
            "Possible command injection: string concatenation in process invocation",
            "Pass arguments as a ProcessStartInfo.ArgumentList collection, not a concatenated command string"),
        check(&[Language::CSharp], r"\b(?:BinaryFormatter|NetDataContractSerializer|SoapFormatter|LosFormatter|ObjectStateFormatter)\b",
            Scan::Tokens, "unsafe-deserialization", "Unsafe deserializer can execute arbitrary code on untrusted input",
            "Use System.Text.Json or DataContractSerializer with a known, restricted set of types"),
        check(&[Language::Java], &format!(r"\.{JVM_SQL}\s*\(\s*(?:{JAVA_CONCAT}|{JAVA_FORMAT})"),
            Scan::Tokens, "sql-injection", "Possible SQL injection: query built by string concatenation or String.format", SQL_HELP),
        check(&[Language::Java], &format!(r"{JVM_HOOK}\s*(?:{JAVA_CONCAT}|{JAVA_FORMAT})"),
            Scan::Tokens, "shell-injection", "Possible command injection: process command built from concatenated strings",
            "Pass the program and each argument as separate strings to ProcessBuilder, never one built command"),
        check(&[Language::Java], r"\bnew\s+(?:[\w.]+\.)?(?:ObjectInputStream|XMLDecoder)\s*\(",
            Scan::Tokens, "unsafe-deserialization", JVM_DESER_MSG, JVM_DESER_HELP),
        check(&[Language::Scala], &format!(r"\.{JVM_SQL}\s*\(\s*(?:{SCALA_INTERP}|{JAVA_CONCAT}|{JAVA_FORMAT})"),
            Scan::Tokens, "sql-injection", "Possible SQL injection: query built by string interpolation or concatenation",
            "Use a PreparedStatement with ? parameters, or a parameterized query API such as doobie or skunk fragments"),
        check(&[Language::Scala], &format!(r"(?:{JVM_HOOK}|\bProcess\s*\()\s*(?:{SCALA_INTERP}|{JAVA_CONCAT})"),
            Scan::Tokens, "shell-injection", "Possible command injection: process command built from interpolated or concatenated strings",
            "Pass the program and each argument as separate strings (scala.sys.process.Process takes a Seq[String]), never one built command"),
        check(&[Language::Scala], r"\bnew\s+(?:[\w.]+\.)?ObjectInputStream\s*\(",
            Scan::Tokens, "unsafe-deserialization", JVM_DESER_MSG, JVM_DESER_HELP),
        check(&[Language::Cpp], r"\b(?:system|popen)\s*\(", Scan::CGlobal, "shell-injection",
            "Use of system()/popen() spawns a shell - a command-injection risk",
            "Use posix_spawn/exec-family with an explicit argument vector, or a vetted process library"),
        check(&[Language::Cpp], r"\b(?:gets|strcpy|strcat|sprintf)\s*\(", Scan::CGlobal, "unsafe-c-call",
            "Memory-unsafe C string function - buffer overflow risk",
            "Use bounded variants (snprintf, strncpy/strncat, fgets) or std::string / std::format"),
    ].into()
});

fn check(
    names: &'static [Language],
    expression: &str,
    pattern: Scan,
    rule: &'static str,
    message: &'static str,
    help: &'static str,
) -> Check {
    Check {
        names,
        expression: Regex::new(expression).unwrap(),
        pattern,
        rule,
        message,
        help,
    }
}

static JSX_IGNORE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:biome-ignore|eslint-disable|statix-ignore|slopdetector-ignore|aislop-ignore).*(?:noDangerouslySetInnerHtml|dangerouslySetInnerHTML|dangerously-set-innerhtml)").unwrap()
});
static JSON_LD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"type=["']application/ld\+json["']|__html\s*:\s*JSON\.stringify\s*\("#).unwrap()
});
static HTML_TEMPLATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?:template|tmpl|tpl)$|createElement\s*\(\s*['"]template['"]\s*\)$"#).unwrap()
});
static SHELL_ARRAY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^spawn\s*\(\s*\[").unwrap());
static SHELL_FIRST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"(?i)^\s*spawn\s*\(\s*\[\s*["'](?:sh|bash|zsh|cmd|cmd\.exe|powershell|pwsh)["']\s*,\s*["'](?:-c|/c)["']"#,
).unwrap()
});
static SHELL_TRUE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"shell\s*:\s*true\b").unwrap());
static PLACEHOLDERS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(placeholders?|placeholderList|bindMarkers?|bindingMarkers?|bindPlaceholders?|bindingPlaceholders?|parameterPlaceholders?|sqlPlaceholders?)(?:\.\w+\([^)]*\))?$").unwrap()
});
static SQL_VALUES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?:,|\)\s*\.(?:all|get|run|values)\s*\()").unwrap());
static INTERPOLATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\$\{\s*([^}]+?)\s*\}").unwrap());

fn line_offsets(text: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(text.match_indices('\n').map(|(index, _)| index + 1))
        .collect()
}

fn preceding(text: &str, index: usize, distance: usize) -> &str {
    let mut start = index.saturating_sub(distance);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..index]
}

fn following(text: &str, index: usize, distance: usize) -> &str {
    let mut end = (index + distance).min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[index..end]
}

fn sql_placeholder(text: &str, index: usize, vars: &mut BTreeMap<String, Regex>) -> bool {
    let next = &text[index..];
    let Some(open) = next.find('`') else {
        return false;
    };
    let Some((literal, suffix)) = next[open + 1..].split_once('`') else {
        return false;
    };
    if !SQL_VALUES.is_match(suffix) {
        return false;
    }
    let expressions: Vec<_> = INTERPOLATION.captures_iter(literal).collect();
    if expressions.is_empty() {
        return false;
    }
    for expression in expressions {
        let Some(matched) = PLACEHOLDERS.captures(expression[1].trim()) else {
            return false;
        };
        let name = &matched[1];
        let declaration = vars.entry(name.to_owned()).or_insert_with(|| {
            Regex::new(&format!(
                r"\b(?:const|let|var)\s+{}\s*=\s*([^;\n]+)",
                regex::escape(name)
            ))
            .unwrap()
        });
        let Some(expr) = declaration
            .captures_iter(preceding(text, index, 4000))
            .last()
        else {
            return false;
        };
        let code = &expr[1];
        if !(code.contains(".join")
            && (code.contains(".fill") || code.contains(".map") && code.contains("=>"))
            && (code.contains("\"?\"") || code.contains("'?'") || code.contains("`${")))
        {
            return false;
        }
    }
    true
}

pub(super) fn scan(context: &Context<'_>) -> Vec<Diagnostic> {
    let mut findings = Vec::new();
    for file in context.files {
        let applicable: Vec<_> = CHECKS
            .iter()
            .filter(|check| check.names.contains(&file.language))
            .filter(|check| {
                check.rule != "dangerously-set-innerhtml"
                    || file.path.ends_with(".tsx")
                    || file.path.ends_with(".jsx")
            })
            .collect();
        if applicable.is_empty() {
            continue;
        }
        let masked = mask_source(&file.text, file.language, true);
        let literals = applicable
            .iter()
            .any(|check| check.pattern == Scan::PreserveLiterals)
            .then(|| mask_source(&file.text, file.language, false));
        let offsets = line_offsets(&file.text);
        let mut placeholders = BTreeMap::new();
        let lines: Vec<_> = file.text.lines().collect();
        for check in applicable {
            let input = match check.pattern {
                Scan::PreserveLiterals => literals.as_deref().unwrap_or(&masked),
                _ => &masked,
            };
            for location in check.expression.find_iter(input) {
                let start = location.start();
                if check.pattern == Scan::PreserveLiterals
                    && masked.as_bytes().get(start) == Some(&b' ')
                {
                    continue;
                }
                let previous = start
                    .checked_sub(1)
                    .and_then(|index| input.as_bytes().get(index));
                if (check.pattern == Scan::Global
                    && previous.is_some_and(|byte| matches!(byte, b'.' | b'>' | b':' | b'\\')))
                    || (check.pattern == Scan::CGlobal
                        && previous.is_some_and(|byte| matches!(byte, b'.' | b'>')))
                {
                    continue;
                }
                let line = offsets.partition_point(|offset| *offset <= start);
                let body = &file.text;
                let ignore = match check.rule {
                    "dangerously-set-innerhtml" => {
                        let older = lines.get(line.saturating_sub(3)..line).unwrap_or_default();
                        older.iter().any(|source| JSX_IGNORE.is_match(source))
                            || JSON_LD.is_match(preceding(body, start, 300))
                            || JSON_LD.is_match(following(body, start, 180))
                    }
                    "innerhtml" => {
                        HTML_TEMPLATE.is_match(preceding(body, start, 200).trim_end())
                            || html::safe_assignment(body, start)
                    }
                    "sql-injection" if check.pattern == Scan::PreserveLiterals => {
                        sql_placeholder(body, start, &mut placeholders)
                    }
                    "shell-injection" if check.pattern == Scan::PreserveLiterals => {
                        let tail = following(body, start, 500);
                        SHELL_ARRAY.is_match(tail)
                            && !SHELL_FIRST.is_match(tail)
                            && !SHELL_TRUE.is_match(tail)
                    }
                    _ => false,
                };
                if !ignore {
                    findings.push(finding(
                        &file.path,
                        &format!("security/{}", check.rule),
                        Severity::Error,
                        line,
                        check.message,
                        check.help,
                    ));
                }
            }
        }
    }
    findings
}
