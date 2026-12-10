use std::collections::HashSet;
use std::fs;
use std::sync::LazyLock;

use regex::Regex;

use super::finding;
use crate::engines::Context;
use crate::engines::tools::mask_source;
use crate::model::{Diagnostic, Language, Severity};

struct Pattern {
    expression: Regex,
    title: &'static str,
    keyword: bool,
}

static PATTERNS: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    [
        (
            r#"(?i)(?:api[_-]?key|apikey)\s*[:=]\s*["']([A-Za-z0-9_-]{20,})["']"#,
            "API key",
            true,
        ),
        (r"AKIA[0-9A-Z]{16}", "AWS Access Key", false),
        (
            r#"(?i)(?:aws[_-]?secret|secret[_-]?key)\s*[:=]\s*["']([A-Za-z0-9/+=]{40})["']"#,
            "AWS Secret Key",
            true,
        ),
        (
            r#"(?i)(?:password|passwd|pwd|secret)\s*[:=]\s*(?:"([^"]{8,})"|'([^']{8,})')"#,
            "Hardcoded password/secret",
            true,
        ),
        (
            r"-----BEGIN (?:RSA |EC |DSA )?PRIVATE KEY-----",
            "Private key",
            false,
        ),
        (
            r"eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
            "JWT token",
            false,
        ),
        (
            r#"(?i)(?:token|bearer)\s*[:=]\s*["']([A-Za-z0-9_-]{20,})["']"#,
            "Authentication token",
            true,
        ),
        (r"gh[pousr]_[A-Za-z0-9_]{36,}", "GitHub token", false),
        (r"xox[baprs]-[A-Za-z0-9-]+", "Slack token", false),
        (
            r#"(?i)(?:mongodb(?:\+srv)?|postgres|mysql|redis)://[^:@/"'`\s]+:[^@"'`\s]+@[^"'`\s]+"#,
            "Database connection string with credentials",
            false,
        ),
    ]
    .map(|(regex, title, keyword)| Pattern {
        expression: Regex::new(regex).unwrap(),
        title,
        keyword,
    })
    .into()
});

static ENV_PLACEHOLDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\$\{[A-Za-z_][A-Za-z0-9_]*\}$").unwrap());
static ACTIONS_REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^\$\{\{\s*[A-Za-z_][\w-]*(?:\.[\w-]+|\[(?:'[\w-]+'|"[\w-]+")\])+\s*\}\}$"#)
        .unwrap()
});
static ACTIONS_FILE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^\.github/workflows/[^/]+|(?:^|/)action)\.ya?ml$").unwrap()
});
static DB_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^[a-z][a-z+.-]*://([^:@/\s]+):([^@/\s]+)@([^/]+)(?:/(.*))?$").unwrap()
});
static GENERATED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:SecureRandom|crypto\.random|randomBytes|randomUUID|random_bytes|secrets\.token|uuid)\b").unwrap()
});
static HEADER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bHeader[A-Za-z0-9_]*\s*=").unwrap());
static SYMBOL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_.-]*$").unwrap());
static CAMEL_CASE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[a-z][A-Z]").unwrap());
static FIXTURE_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|/)(?:__fixtures__|__mocks__|cypress|demo|demos|e2e-tests?|examples?|fixtures?|playwright|samples?|seeders?|seeds?|storetest|testdata|tests?|tools/sharedchannel-test)(?:/|$)|(?:^|/)db/seeds\.[^/]+$").unwrap()
});
static FIXTURE_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:fixture|mock|sample|seed|test)\b|(?:^|[^A-Za-z])B?Test[A-Z_]").unwrap()
});
static FIXTURE_VALUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:password1!?\.?|passwd\+us3r\d+|sys@dmin-sample\d+|usr@mmtest\d+|test(?:ing)?[-_ ]?(?:password|secret)?\d*)$").unwrap()
});
static SHAPE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:<(?:your[-_ ])?(?:client[-_ ]?)?(?:password|passwd|pwd|secret|pass)>|your[-_ ](?:client[-_ ]?)?(?:password|passwd|pwd|secret|pass)(?:[-_ ]here)?)$").unwrap()
});
static POSTHOG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^phc_[A-Za-z0-9_-]{20,}$").unwrap());
static MASKED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[*xX]{6,}$").unwrap());
static UI_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|/)(?:locales?|i18n|l10n|lang|langs|languages|translations?)/|(?:^|/)[a-z]{2}(?:[-_][A-Za-z]{2})?\.json$").unwrap()
});
static UI_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:awaiting|caption|description|enter|error|forgot|help|hint|invalid|label|message|msg|placeholder|prompt|status|text|title|tooltip|waiting)").unwrap()
});
static UI_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:enter|type|confirm|provide|choose|create|reset|forgot|forgotten|change|update|incorrect|invalid|wrong|required|your|must|should|contain|contains|include|includes|least|characters?|minimum|maximum|match|matches|long)\b").unwrap()
});

fn database_placeholder(value: &str) -> bool {
    let Some(capture) = DB_URL.captures(value) else {
        return false;
    };
    let user = capture[1].to_ascii_lowercase();
    let password = capture[2].to_ascii_lowercase();
    let address = capture[3].to_ascii_lowercase();
    let generic = [
        "example",
        "host",
        "localhost",
        "pass",
        "password",
        "pw",
        "user",
        "username",
    ];
    if generic.contains(&user.as_str()) && generic.contains(&password.as_str()) {
        return true;
    }
    let locality = address.starts_with("localhost")
        || address.starts_with("127.0.0.1")
        || address.starts_with("[::1]");
    let db = capture.get(4).map_or("", |name| name.as_str());
    locality
        && (["pass", "password", "pw", "mostest"].contains(&password.as_str())
            || [
                "demo", "dummy", "fake", "local", "sample", "test", "testing",
            ]
            .iter()
            .any(|prefix| password.starts_with(prefix))
            || ["test", "sample", "fixture"]
                .iter()
                .any(|part| db.contains(part)))
}

fn inside_quote(line: &str) -> bool {
    let mut quote = None;
    let mut escaped = false;
    for byte in line.bytes() {
        if escaped {
            escaped = false;
            continue;
        }
        if byte == b'\\' {
            escaped = true;
            continue;
        }
        match quote {
            Some(open) if byte == open => quote = None,
            None if matches!(byte, b'"' | b'\'' | b'`') => quote = Some(byte),
            _ => {}
        }
    }
    quote.is_some()
}

fn ignore(path: &str, title: &str, line: &str, prefix: &str, value: &str) -> bool {
    let value = value.trim();
    let lower = value.to_ascii_lowercase();
    if ENV_PLACEHOLDER.is_match(value)
        || [
            "changeme",
            "password",
            "secret",
            "xxx",
            "todo",
            "replace_me",
        ]
        .contains(&lower.as_str())
        || database_placeholder(value)
        || GENERATED.is_match(line)
        || GENERATED.is_match(value)
        || MASKED.is_match(value)
        || ["mmtest", "sample", "testing"]
            .iter()
            .any(|part| lower.contains(part))
    {
        return true;
    }
    if title == "Hardcoded password/secret"
        && (SHAPE.is_match(value)
            || ACTIONS_FILE.is_match(path) && ACTIONS_REFERENCE.is_match(value))
    {
        return true;
    }
    if title == "API key" && POSTHOG.is_match(value) {
        return true;
    }
    if HEADER.is_match(line)
        && (matches!(lower.as_str(), "token" | "bearer" | "authorization")
            || value.starts_with("X-"))
    {
        return true;
    }
    if (FIXTURE_PATH.is_match(path) || FIXTURE_LINE.is_match(line))
        && (FIXTURE_VALUE.is_match(value)
            || ["localhost", "mattermost_test", "_test", "sample", "test"]
                .iter()
                .any(|part| lower.contains(part)))
    {
        return true;
    }
    if matches!(title, "Hardcoded password/secret" | "Authentication token")
        && !lower.starts_with("process.env.")
        && SYMBOL.is_match(value)
        && !value.bytes().any(|byte| byte.is_ascii_digit())
        && (value.contains(['_', '.']) || CAMEL_CASE.is_match(value))
    {
        return true;
    }
    if title == "Hardcoded password/secret" && value.split_whitespace().count() > 1 {
        let identifier = prefix
            .rsplit(|ch: char| !ch.is_ascii_alphanumeric() && !matches!(ch, '_' | '$' | '-'))
            .next()
            .unwrap_or("");
        if (UI_KEY.is_match(identifier) || UI_PATH.is_match(path) || UI_TEXT.is_match(value))
            && value
                .chars()
                .all(|ch| ch.is_alphanumeric() || ch.is_whitespace() || "'.,!?:;()-".contains(ch))
        {
            return true;
        }
    }
    false
}

fn scan_text(path: &str, text: &str, language: Option<Language>, findings: &mut Vec<Diagnostic>) {
    let masked = language.map(|lang| mask_source(text, lang, false));
    let source = masked.as_deref().unwrap_or(text);
    let offsets: Vec<_> = std::iter::once(0)
        .chain(source.match_indices('\n').map(|(index, _)| index + 1))
        .collect();
    for pattern in PATTERNS.iter() {
        for matched in pattern.expression.captures_iter(source) {
            let item = matched.get(0).expect("regex match");
            let value = matched
                .get(1)
                .or_else(|| matched.get(2))
                .unwrap_or(item)
                .as_str();
            let line = offsets.partition_point(|index| *index <= item.start());
            let start = offsets[line - 1];
            let end = offsets.get(line).copied().unwrap_or(source.len());
            let pre = &source[start..item.start()];
            if pattern.keyword && inside_quote(pre)
                || ignore(path, pattern.title, &source[start..end], pre, value)
            {
                continue;
            }
            findings.push(finding(
                path,
                "security/hardcoded-secret",
                Severity::Error,
                line,
                format!("Possible {} detected in source code", pattern.title),
                "Move secrets to environment variables or a secrets manager",
            ));
        }
    }
}

pub(super) fn scan(context: &Context<'_>) -> Vec<Diagnostic> {
    let mut findings = Vec::new();
    let mut known = HashSet::new();
    for file in context.files {
        known.insert(file.path.as_str());
        scan_text(&file.path, &file.text, Some(file.language), &mut findings);
    }
    for file in context.candidates {
        if known.contains(file.as_str())
            || !(file.ends_with(".env")
                || file.ends_with(".yaml")
                || file.ends_with(".yml")
                || file.ends_with(".json")
                || file.ends_with(".toml"))
        {
            continue;
        }
        let path = context.root.join(file);
        if path
            .metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() < 5_000_000)
            && let Ok(text) = fs::read_to_string(path)
        {
            scan_text(file, &text, None, &mut findings);
        }
    }
    findings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_configuration_examples_and_does_not_expose_values_in_reports() {
        let input = "password = 'changeme'\n# password = 'placeholder1'\npassword = 'Pretend_Credential42'\n";
        let mut findings = Vec::new();
        scan_text(
            "src/config.py",
            input,
            Some(Language::Python),
            &mut findings,
        );
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].line, 3);
        assert!(!findings[0].message.contains("Pretend_Credential42"));
    }
}
