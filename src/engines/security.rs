#[path = "security/audit.rs"]
mod audit;
#[path = "security/html.rs"]
mod html;
#[path = "security/jvm.rs"]
mod jvm;
#[path = "security/risky.rs"]
mod risky;
#[path = "security/secrets.rs"]
mod secrets;

use crate::engines::Context;
use crate::model::{Diagnostic, EngineName, EngineResult, Severity};

const ENGINE: EngineName = EngineName::Security;

fn finding(
    file: impl Into<String>,
    rule: &str,
    level: Severity,
    line: usize,
    message: impl Into<String>,
    help: impl Into<String>,
) -> Diagnostic {
    let mut diagnostic = Diagnostic::new(ENGINE, rule, level, file, line, 0, message, help);
    diagnostic.category = "Security".into();
    diagnostic
}

pub fn run(context: &Context<'_>) -> EngineResult {
    let (mut secret_findings, mut risky_findings) =
        rayon::join(|| secrets::scan(context), || risky::scan(context));
    let (mut jvm_findings, mut dependency_findings) = rayon::join(
        || jvm::scan(context),
        || {
            if context.config.security.audit {
                audit::scan(context)
            } else {
                Vec::new()
            }
        },
    );
    secret_findings.append(&mut risky_findings);
    secret_findings.append(&mut jvm_findings);
    secret_findings.append(&mut dependency_findings);
    let mut result = EngineResult::new(ENGINE, secret_findings);
    result.failed = result
        .diagnostics
        .iter()
        .any(|entry| entry.rule == "security/jvm-analysis-failed");
    result
}
