use rayon::prelude::*;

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

const UNREACHABLE_MESSAGE: &str = "Code after return/throw statement is unreachable";
const UNREACHABLE_HELP: &str = "Remove the unreachable code or restructure the control flow";

pub fn run(context: &Context<'_>) -> EngineResult {
    let manifest = imports::ImportEnvironment::load(context);
    let go_index = compiled::GoIndex::new(context);
    let per_file: Vec<_> = context
        .files
        .par_iter()
        .map(|file| {
            let source = lex::Source::new(file);
            let mut findings = Vec::new();
            let mut exports = js_ast::ExportedTypes::default();
            let mut imports = Vec::new();
            general::run(&source, &mut findings);
            match file.language {
                Language::JavaScript | Language::TypeScript => {
                    if !js_ast::run(&source, &mut exports, &mut findings) {
                        general::unreachable_fallback(&source, &mut findings);
                    }
                }
                Language::Python => python::run(&source, &mut findings),
                _ => compiled::run(&source, context, &go_index, &mut findings),
            }
            imports::check_file(context, &manifest, &source, &mut imports);
            (findings, exports, imports)
        })
        .collect();
    let mut findings = Vec::new();
    let mut import_findings = Vec::new();
    let mut seen = Default::default();
    for (file, (local, exports, imports)) in context.files.iter().zip(per_file) {
        exports.append_findings(file, local, &mut seen, &mut findings);
        import_findings.extend(imports);
    }
    let test_findings: Vec<_> = context
        .test_files
        .par_iter()
        .flat_map_iter(|file| {
            let source = lex::Source::new(file);
            let mut local = Vec::new();
            general::test(&source, &mut local);
            if file.language == Language::Rust {
                compiled::test_rust(&source, &mut local);
            }
            local
        })
        .collect();
    findings.extend(test_findings);
    findings.extend(import_findings);
    imports::check_project(context, &mut findings);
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
