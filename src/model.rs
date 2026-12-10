use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EngineName {
    Format,
    Lint,
    CodeQuality,
    AiSlop,
    Architecture,
    Security,
}

impl EngineName {
    pub const ALL: [Self; 6] = [
        Self::Format,
        Self::Lint,
        Self::CodeQuality,
        Self::AiSlop,
        Self::Architecture,
        Self::Security,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Format => "format",
            Self::Lint => "lint",
            Self::CodeQuality => "code-quality",
            Self::AiSlop => "ai-slop",
            Self::Architecture => "architecture",
            Self::Security => "security",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Format => "Formatting",
            Self::Lint => "Linting",
            Self::CodeQuality => "Code Quality",
            Self::AiSlop => "AI Slop",
            Self::Architecture => "Architecture",
            Self::Security => "Security",
        }
    }
}

impl fmt::Display for EngineName {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Language {
    TypeScript,
    JavaScript,
    Python,
    Go,
    Rust,
    Ruby,
    Php,
    Java,
    Scala,
    CSharp,
    Cpp,
}

impl Language {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TypeScript => "typescript",
            Self::JavaScript => "javascript",
            Self::Python => "python",
            Self::Go => "go",
            Self::Rust => "rust",
            Self::Ruby => "ruby",
            Self::Php => "php",
            Self::Java => "java",
            Self::Scala => "scala",
            Self::CSharp => "csharp",
            Self::Cpp => "cpp",
        }
    }

    pub fn from_path(path: &str) -> Option<Self> {
        Some(match Path::new(path).extension()?.to_str()? {
            "ts" | "tsx" => Self::TypeScript,
            "js" | "jsx" | "mjs" | "cjs" => Self::JavaScript,
            "py" => Self::Python,
            "go" => Self::Go,
            "rs" => Self::Rust,
            "rb" => Self::Ruby,
            "php" => Self::Php,
            "java" => Self::Java,
            "sc" | "scala" => Self::Scala,
            "cs" => Self::CSharp,
            "c" | "cc" | "cpp" | "cxx" | "h" | "hh" | "hpp" | "hxx" => Self::Cpp,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone)]
pub struct SourceFile {
    pub path: String,
    pub language: Language,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
    Info,
}

impl Severity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "info",
        }
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Diagnostic {
    pub file_path: String,
    pub engine: EngineName,
    pub rule: String,
    pub severity: Severity,
    pub message: String,
    pub help: String,
    pub line: usize,
    pub column: usize,
    pub category: String,
    pub fixable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change_context: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baselined: Option<bool>,
}

impl Diagnostic {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        engine: EngineName,
        rule: impl Into<String>,
        severity: Severity,
        file_path: impl Into<String>,
        line: usize,
        column: usize,
        message: impl Into<String>,
        help: impl Into<String>,
    ) -> Self {
        Self {
            engine,
            rule: rule.into(),
            severity,
            file_path: file_path.into(),
            line,
            column,
            message: message.into(),
            help: help.into(),
            category: engine.label().into(),
            fixable: false,
            detail: None,
            change_context: None,
            baselined: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct EngineResult {
    pub engine: EngineName,
    pub diagnostics: Vec<Diagnostic>,
    pub elapsed: f64,
    pub skipped: bool,
    pub skip_reason: Option<String>,
    pub missing_tools: Vec<String>,
    pub failed: bool,
}

impl EngineResult {
    pub fn new(engine: EngineName, diagnostics: Vec<Diagnostic>) -> Self {
        Self {
            engine,
            diagnostics,
            elapsed: 0.0,
            skipped: false,
            skip_reason: None,
            missing_tools: Vec::new(),
            failed: false,
        }
    }
}
