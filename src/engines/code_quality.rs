#[path = "code_quality/complexity.rs"]
mod complexity;
#[path = "code_quality/initializers.rs"]
mod initializers;
#[path = "code_quality/knip.rs"]
mod knip;
#[path = "code_quality/patterns.rs"]
mod patterns;

use rayon::prelude::*;

use crate::engines::Context;
use crate::engines::tools::is_generated;
use crate::model::{Diagnostic, EngineName, EngineResult, Language, Severity};

const ENGINE: EngineName = EngineName::CodeQuality;

fn finding(
    path: &str,
    rule: &str,
    line: usize,
    message: impl Into<String>,
    help: impl Into<String>,
    detail: Option<String>,
) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(
        ENGINE,
        rule,
        Severity::Warning,
        path,
        line,
        0,
        message,
        help,
    );
    diagnostic.category = "Complexity".into();
    diagnostic.detail = detail;
    diagnostic
}

pub fn run(context: &Context<'_>) -> EngineResult {
    let javascript = |language| matches!(language, Language::JavaScript | Language::TypeScript);
    let js = context.files.iter().any(|file| javascript(file.language));
    let local = || {
        let per_file: Vec<_> = context
            .files
            .par_iter()
            .filter(|file| !is_generated(file))
            .map(|file| {
                let mut complexity_findings = Vec::new();
                let mut chain_findings = Vec::new();
                let mut duplicate_findings = Vec::new();
                let quality = context.config.quality_for(&file.path);
                complexity::check(
                    file,
                    complexity::Limits {
                        max_function_loc: quality.max_function_loc,
                        max_file_loc: quality.max_file_loc,
                        max_nesting: quality.max_nesting,
                        max_params: quality.max_params,
                    },
                    &mut complexity_findings,
                );
                if javascript(file.language) {
                    patterns::repeated_chains(file, &mut chain_findings);
                    patterns::duplicate_blocks(file, &mut duplicate_findings);
                }
                (complexity_findings, chain_findings, duplicate_findings)
            })
            .collect();
        let mut complexity_findings = Vec::new();
        let mut chain_findings = Vec::new();
        let mut duplicate_findings = Vec::new();
        for (complexity, chains, duplicates) in per_file {
            complexity_findings.extend(complexity);
            chain_findings.extend(chains);
            duplicate_findings.extend(duplicates);
        }
        complexity_findings.append(&mut chain_findings);
        complexity_findings.append(&mut duplicate_findings);
        complexity_findings
    };
    let findings = if js {
        let (mut external, mut findings) = rayon::join(|| knip::run(context), local);
        external.append(&mut findings);
        external
    } else {
        local()
    };
    EngineResult::new(ENGINE, findings)
}
