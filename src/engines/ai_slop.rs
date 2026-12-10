use crate::engines::Context;
use crate::model::{Diagnostic, EngineName, EngineResult, Language, Severity, SourceFile};

macro_rules! re {
    ($pattern:literal) => {{
        static REGEX: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new($pattern).expect("valid detector regex"));
        &*REGEX
    }};
}

mod comments;
mod compiled;
mod general;
mod imports;
mod js_ast;
mod lex;
mod python;

pub fn run(context: &Context<'_>) -> EngineResult {
    let mut findings = Vec::new();
    let mut exported_types = js_ast::ExportedTypes::new();
    for file in context.files {
        let source = lex::Source::new(file);
        general::run(&source, &mut findings);
        if is_js(file.language) {
            js_ast::run(&source, &mut exported_types, &mut findings);
        }
        match file.language {
            Language::Python => python::run(&source, &mut findings),
            Language::Go
            | Language::Rust
            | Language::Ruby
            | Language::Java
            | Language::Scala
            | Language::CSharp
            | Language::Cpp => compiled::run(&source, context, &mut findings),
            _ => {}
        }
    }
    for file in context.test_files {
        general::test(&lex::Source::new(file), &mut findings);
        if file.language == Language::Rust {
            compiled::test_rust(&lex::Source::new(file), &mut findings);
        }
    }
    imports::run(context, &mut findings);
    EngineResult::new(EngineName::AiSlop, findings)
}

#[allow(clippy::too_many_arguments)]
fn finding(
    file: &SourceFile,
    rule: &str,
    severity: Severity,
    line: usize,
    column: usize,
    message: impl Into<String>,
    help: impl Into<String>,
    fixable: bool,
) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(
        EngineName::AiSlop,
        format!("ai-slop/{rule}"),
        severity,
        &file.path,
        line,
        column,
        message,
        help,
    );
    diagnostic.category = "AI Slop".into();
    diagnostic.fixable = fixable;
    diagnostic
}

fn is_js(language: Language) -> bool {
    matches!(language, Language::JavaScript | Language::TypeScript)
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches([' ', '\t']).len()
}

fn is_non_production(path: &str) -> bool {
    let dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
    let known_dirs = re!(
        r"(?i)^(?:scripts|bin|examples?|demos?|docs?|bench|benches|benchmarks?|fixtures?|templates?|__fixtures__|__mocks__|__tests__|prototypes?|experiments?|vendor|_vendor|vendored|third_party|blib2to3|lib2to3|cli|cli-[\w-]+|[\w-]+-cli)$"
    );
    dir.split('/').any(|segment| known_dirs.is_match(segment))
        || re!(r"(?i)(?:^|/)(?:(?:prototype|experiment)(?:[-_.][^/]*)?|(?:benchmark|bench|demo|example|script|seed|migrate|profile|smoke|stress|load|debug|repro)[-_.][^/]*)\.[mc]?[jt]sx?$|(?:^|/)[^/]+[-_](?:benchmark|bench|demo|example|prototype|experiment)\.[mc]?[jt]sx?$").is_match(path)
}

fn contains_name(text: &str, name: &str) -> bool {
    text.match_indices(name).any(|(start, occurrence)| {
        let word = |character: char| character.is_alphanumeric() || matches!(character, '_' | '$');
        !text[..start].chars().next_back().is_some_and(word)
            && !text[start + occurrence.len()..]
                .chars()
                .next()
                .is_some_and(word)
    })
}
