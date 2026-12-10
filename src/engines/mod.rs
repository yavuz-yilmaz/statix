use std::path::Path;
use std::time::Instant;

use rayon::prelude::*;

use crate::config::Config;
use crate::model::{EngineName, EngineResult, SourceFile};

pub mod ai_slop;
pub mod architecture;
pub mod code_quality;
pub mod format;
pub mod lint;
pub mod security;
pub mod tools;

#[derive(Clone, Copy)]
pub struct Context<'a> {
    pub root: &'a Path,
    pub config: &'a Config,
    pub files: &'a [SourceFile],
    pub test_files: &'a [SourceFile],
    pub project_files: &'a [SourceFile],
    pub candidates: &'a [String],
    pub project_candidates: &'a [String],
    pub full_scan: bool,
    pub jvm_security: bool,
}

pub fn run(context: &Context<'_>) -> Vec<EngineResult> {
    EngineName::ALL
        .into_par_iter()
        .filter(|engine| context.config.enabled(*engine))
        .map(|engine| {
            let start = Instant::now();
            let mut result = match engine {
                EngineName::Format => format::run(context),
                EngineName::Lint => lint::run(context),
                EngineName::CodeQuality => code_quality::run(context),
                EngineName::AiSlop => ai_slop::run(context),
                EngineName::Architecture => architecture::run(context),
                EngineName::Security => security::run(context),
            };
            result.elapsed = start.elapsed().as_secs_f64() * 1_000.0;
            result
        })
        .collect()
}
