use crate::model::{Diagnostic, Language, Severity};

use super::{finding, is_non_production, lex::Source};

pub(super) fn run(source: &Source<'_>, out: &mut Vec<Diagnostic>) {
    if (!source.raw().contains('#')
        && !source.raw().contains("//")
        && !source.raw().contains("/**"))
        || is_non_production(&source.file.path)
    {
        return;
    }
    let raw: Vec<_> = source.raw().split('\n').collect();
    trivial_comments(source, &raw, out);
    if source.file.language != Language::Cpp {
        comment_blocks(source, &raw, out);
    }
}

fn line_comment(line: &str) -> bool {
    (line.starts_with("//") && !line.starts_with("///") && !line.starts_with("//!"))
        || (line.starts_with('#') && !line.starts_with("#!"))
}

fn comment_body(line: &str) -> &str {
    line.strip_prefix("//")
        .or_else(|| line.strip_prefix('#'))
        .unwrap_or(line)
        .trim()
}

fn declaration_for_trivial(language: Language, lines: &[&str]) -> bool {
    let relevant = matches!(
        language,
        Language::Go | Language::Rust | Language::Ruby | Language::Java | Language::Php
    );
    if !relevant {
        return false;
    }
    lines
        .iter()
        .map(|line| line.trim())
        .find(|line| {
            !line.is_empty()
                && if language == Language::Ruby {
                    !line.starts_with('#') || line.starts_with("#!")
                } else {
                    !line.starts_with("//") && !line.starts_with('#')
                }
        })
        .is_some_and(|line| declaration(language, line))
}

fn config_section(comment: &str, body: &str, next: &str) -> bool {
    let next = next.trim();
    re!(r"^(?:test|use|loader|rules|plugins|resolve|module|build|server|optimizeDeps|defineConfig|config):\s*[\[{]").is_match(next)
        || re!(r#"\b(?:test|use|loader)\s*:\s*["'/\[]"#).is_match(next)
        || (body.encode_utf16().count() < 30 && re!(r"^[A-Za-z0-9_$-]+\s*:\s*[\[{]").is_match(next))
        || (re!(r"(?i)^//\s*(Vue|React|Build|Styles|Scripts|Assets|Images|Fonts|Icons)").is_match(comment)
            && re!(r":\s*\{").is_match(next))
}

fn trivial_comments(source: &Source<'_>, raw: &[&str], out: &mut Vec<Diagnostic>) {
    let mut findings = Vec::new();
    let tooling = re!(r"(?i)(?:webpack|vite|rollup|rspack|esbuild|tsup|unbuild|babel|postcss|tailwind|prettier|eslint|next|nuxt|svelte|astro|craco|jest|vitest|playwright|karma)\.config\.[^/]+$").is_match(&source.file.path);
    for (i, original) in raw.iter().enumerate() {
        let line = original.trim();
        if !line_comment(line) {
            continue;
        }
        let body = comment_body(line);
        let previous = i
            .checked_sub(1)
            .and_then(|at| raw.get(at))
            .map_or("", |line| line.trim());
        let next = raw.get(i + 1).copied();
        if body.encode_utf16().count() > 60
            || re!(r"(?i)\b(?:because|since|note|todo|fixme|hack|warn|warning|workaround|caveat|important|assumes?|if|when|unless|until|only|except|otherwise|needs?|must|should|ensure|avoid|prevent|requires?)\b").is_match(body)
            || re!(r"[({=;}\]>─━═╌╍┄┅│┃]|^-{3,}").is_match(body)
            || next.is_some_and(|line| line.trim().is_empty() || line_comment(line.trim()))
            || line_comment(previous)
            || declaration_for_trivial(source.file.language, &raw[i + 1..])
            || (tooling && next.is_some_and(|next| config_section(line, body, next)))
        {
            continue;
        }

        let pattern = if line.starts_with("//") {
            re!(
                r"(?i)//\s*(?:This (?:function|method|class|variable|constant) |(?:Import|Defin|Initializ|Setting|Set\s+up|Setup|Return|Check|Loop|Iterat|Creat|Updat|Delet|Remov|Handl|Get|Fetch|Increment|Decrement|Writ|Runn|Run|Pars|Execut|Extract|Sav|Load|Build|Start|Stopp|Stop|Clean(?:up|\s+up)?|Configur|Validat|Process|Queue|Fire|Emit|Dispatch|Log|Print|Render)(?:e|es|ing|s)?\b)"
            )
        } else {
            re!(
                r"(?i)^#\s*(?:This (?:function|method|class) |(?:Import|Defin|Initializ|Setting|Set\s+up|Setup|Return|Check|Loop|Iterat|Creat|Updat|Delet|Remov|Handl|Get|Fetch|Increment|Decrement|Writ|Runn|Run|Pars|Execut|Extract|Sav|Load|Build|Start|Stopp|Stop|Clean(?:up|\s+up)?|Configur|Validat|Process|Queue|Fire|Emit|Dispatch|Log|Print|Render)(?:e|es|ing|s)?\b)"
            )
        };
        if !pattern.is_match(line) {
            continue;
        }
        findings.push(finding(
            source.file,
            "trivial-comment",
            Severity::Warning,
            i + 1,
            0,
            "Trivial comment that restates the code",
            "Remove comments that don't add information beyond what the code already expresses",
            true,
        ));
    }
    if findings.is_empty() {
        return;
    }
    let code_line_count = raw.iter().filter(|line| !line.trim().is_empty()).count();
    if findings.len() * 50 >= code_line_count {
        out.extend(findings);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Line,
    Doc,
}

struct Block<'a> {
    kind: Kind,
    line: usize,
    raw: &'a [&'a str],
    prose: Vec<&'a str>,
    next: &'a str,
}

fn prefix(line: &str, language: Language) -> Option<&str> {
    let line = line.trim_start();
    if !line.starts_with(['/', '#']) || crate::scan::contains_ignore_marker(line) {
        return None;
    }
    match language {
        Language::Python | Language::Ruby if !line.starts_with("#!") => line.strip_prefix('#'),
        Language::Php if !line.starts_with("#!") => {
            line.strip_prefix("//").or_else(|| line.strip_prefix('#'))
        }
        Language::Python | Language::Ruby => None,
        _ => line.strip_prefix("//"),
    }
}

fn block_text(line: &str) -> &str {
    let line = line.trim();
    let line = if line.starts_with("/**") {
        line[1..].trim_start_matches('*')
    } else {
        line
    };
    line.trim_end_matches("*/")
        .trim_end_matches('*')
        .trim_start_matches('*')
        .trim()
}

fn comment_blocks(source: &Source<'_>, raw: &[&str], out: &mut Vec<Diagnostic>) {
    let language = source.file.language;
    let mut i = 0;
    while i < raw.len() {
        let start = i;
        let trimmed = raw[i].trim();
        let kind;
        let mut prose = Vec::new();
        if prefix(raw[i], language).is_some() {
            kind = Kind::Line;
            while let Some(text) = raw.get(i).and_then(|line| prefix(line, language)) {
                prose.push(text.strip_prefix([' ', '\t']).unwrap_or(text));
                i += 1;
            }
        } else if trimmed.starts_with("/**") {
            kind = Kind::Doc;
            loop {
                let text = block_text(raw[i]);
                if !text.is_empty() && !text.starts_with('@') {
                    prose.push(text);
                }
                let close = raw[i].trim_end().ends_with("*/");
                i += 1;
                if close || i == raw.len() {
                    break;
                }
            }
        } else {
            i += 1;
            continue;
        }

        let next = raw[i..]
            .iter()
            .find(|line| !line.trim().is_empty())
            .map_or("", |line| *line);
        let block = Block {
            kind,
            line: start + 1,
            raw: &raw[start..i],
            prose,
            next,
        };
        let joined = block.prose.join(" ");
        if exempt(&block, &joined) {
            continue;
        }
        if let Some(reason) = meta_reason(&joined) {
            let mut d = finding(
                source.file,
                "meta-comment",
                Severity::Warning,
                block.line,
                0,
                format!("Meta/plan comment ({reason})"),
                "Remove — references to the build plan or before/after code state belong in PR descriptions and commit messages, not source.",
                false,
            );
            d.category = "Comments".into();
            out.push(d);
        }
        if let Some(reason) = narrative_reason(&block, language, &joined) {
            let mut d = finding(
                source.file,
                "narrative-comment",
                Severity::Warning,
                block.line,
                0,
                format!("Narrative comment block ({reason})"),
                "Remove — narrative/decorative comments belong in PR descriptions, not source. Code should be self-explanatory.",
                true,
            );
            d.category = "Comments".into();
            out.push(d);
        }
    }
}

fn exempt(block: &Block<'_>, text: &str) -> bool {
    if block.line == 1 && re!(r"(?i)copyright|license|spdx-license-identifier").is_match(text) {
        return true;
    }
    if block.raw.iter().any(|line| re!(r"\b(?:biome-ignore|eslint-disable|ts-ignore|ts-expect-error|@ts-\w+|noqa|pylint:\s*disable|rubocop:disable|noinspection|phpcs:disable)\b").is_match(line)) {
        return true;
    }
    if block.kind == Kind::Line {
        return block
            .raw
            .iter()
            .filter(|line| !line.trim().is_empty())
            .all(|line| {
                let line = line.trim_start();
                line.starts_with("///") || line.starts_with("//!")
            });
    }
    block.raw.iter().any(|line| {
        re!(r"(?i)^@(?:deprecated|see|example|type|returns?|param|throws|typedef|callback|override|template|internal|public|private|protected|experimental|alpha|beta|since|todo|link|license|preserve|swagger|openapi|route|group|summary|description|operationid|responses?|request|requestbody|security|tags?|path|body|query|queryparam|headers?|produces|accept|middleware|api(?:name|define|group|param|query|body|header|success|error|example|version|description|permission|use|ignore|private)?|namespace|category)\b").is_match(block_text(line))
    })
}

fn meta_reason(text: &str) -> Option<&'static str> {
    if text.trim().is_empty()
        || re!(r"(?i)\b(?:because|since|otherwise|todo|fixme|hack|note:|reason:|workaround|see\s+(?:issue|#))\b").is_match(text)
    {
        return None;
    }
    let plan = re!(
        r"(?i)^(?:stage|step|phase)\s+\d+\s*[:.\-–—]|\bstep\s+\d+\s+of\s+the\s+plan\b|\bas\s+(?:per|requested)\s+(?:the\s+)?(?:requirements?|spec|task|ticket|prompt|instructions?)\b|\bper\s+the\s+(?:spec|requirements?|task|ticket|plan|prompt|instructions?)\b|\bfrom\s+the\s+(?:task|todo|plan|spec|ticket|prompt|requirements?)\b|\bimplement(?:ing|s|ed)?\s+use\s*case\s+\d*|\b(?:requirements?\s+doc|requirement\s+\d+)\b|\bas\s+(?:instructed|specified|outlined)\s+(?:above|below|in\s+the)\b"
    );
    let change = re!(
        r"(?i)\bpreviously[,:]?\s+(?:this|we|it|the)\b|\bused\s+to\s+(?:be|use|call|return|do|have|rely)\b|\bchanged\s+(?:\w+\s+){0,3}from\s+.+\bto\b|\bno\s+longer\s+(?:needed|used|required|necessary|calls?|returns?|does)\b|\bthis\s+was\s+.+\bbut\s+now\b|\bwe\s+(?:now|used\s+to)\s+(?:no\s+longer\s+)?(?:use|call|return|do|have)\b|\breplaced\s+the\s+(?:old|previous|former)\b|\b(?:was|were)\s+(?:renamed|moved|removed|refactored|extracted)\s+(?:from|to|out\s+of)\b"
    );
    if plan.is_match(text) {
        Some("plan/process reference")
    } else if change.is_match(text) {
        Some("before/after state narration")
    } else {
        None
    }
}

fn narrative_reason(block: &Block<'_>, language: Language, joined: &str) -> Option<&'static str> {
    if (language == Language::Java && block.kind == Kind::Doc)
        || (language == Language::Go && go_doc(block))
        || (language == Language::Ruby
            && block.kind == Kind::Line
            && block
                .raw
                .iter()
                .any(|line| re!(r"^\s*#\s*(?:#|@\w+|:[\w-]+:|=begin|=end)").is_match(line)))
    {
        return None;
    }

    if block.kind == Kind::Line {
        if block
            .prose
            .iter()
            .any(|line| re!(r"^[-=─━~_*#]{6,}$|^[-=─━~_*#]{3,}.+?[-=─━~_*#]{3,}$").is_match(line))
        {
            return Some("decorative separator");
        }
        if block
            .prose
            .iter()
            .any(|line| re!(r"(?i)^(?:Phase|Step|Section|Part)\s+\d+[:.-]").is_match(line))
        {
            return Some("phase/section header");
        }
        if language == Language::Ruby && re!(r"^\s*(?:class|module)\s+[A-Z]").is_match(block.next) {
            return None;
        }
    }

    let why = re!(
        r"(?i)\b(?:because|since|otherwise|workaround|caveat|warning|important|assumes?|note:|bug|issue|see\s+(?:issue|above|below)|in\s+prod|in\s+production|breaks?\s+when|fails?\s+when|never\s+(?:bundle|cache|retry|persist)|must\s+run|must\s+be|has\s+to\s+be|hack\s+for|fix\s+for|reason:|to\s+avoid|to\s+ensure|to\s+prevent|in\s+order\s+to|necessary|guarantee[sd]?|prevents?|regardless\s+of|required\s+(?:for|to|by)|for\s+example|e\.g\.|i\.e\.|useful\s+(?:for|when)|intended\s+to|on\s+purpose|by\s+design|ideally|however|although|even\s+though|despite|whereas|unfortunately|trade-?off|first\s+need)\b"
    );
    let doc_marker = re!(
        r"(?i)`[^`]+`|\|\s*[-:]+\s*\||```|\b(?:note|warning|warn|caveat|example|caution|see|todo|fixme|hack|reason|deprecated|deprecation|migration|legacy|historical|context):|\(e\.g\.[^)]+\)|\(i\.e\.[^)]+\)|\b\w+\.\w+(?:\.\w+)+\b|\[[\w/.-]+\]"
    );
    if why.is_match(joined)
        || doc_marker.is_match(joined)
        || block.prose.iter().any(|line| re!(r"^-\s").is_match(line))
    {
        return None;
    }

    let declaration = declaration(language, block.next);
    let cross = re!(r"(?i)\b(?:will then be|used by|called from|called later|see (?:above|below|later|earlier)|replaces the|matches the one|we moved|we used to|refactor(?:ed)? from)\b|\bcombined with\b.*\bthis\b").is_match(joined);
    let explanatory = |line: &str| {
        re!(r#"^(?:Matches|Detects|Represents|Holds|Stores|Tracks|Handles|Manages|Controls|Contains|Captures|Encapsulates|Wraps|Describes)\s+[A-Za-z`'"]"#).is_match(line)
    };
    let justification = |line: &str| {
        re!(r"(?i)^(?:The idea here|The trick is|This was needed|Originally,?)|^This\s+(?:function|method|class|module|component|hook|util|helper|handler|service)\b|^It\s+(?:does|handles|takes|returns|processes|reads|writes|sends|fetches|loads|creates|deletes|updates|parses|validates)\b|^(?:First|Then|Finally|Next|Lastly|Subsequently),?\s+(?:it|we|the\s+(?:function|method|class))\b").is_match(line)
    };
    let signal = cross
        || block
            .prose
            .iter()
            .any(|line| explanatory(line) || justification(line));
    if block.prose.len() >= 3 && declaration && signal {
        return Some(if block.kind == Kind::Doc {
            "JSDoc preamble with slop signal"
        } else {
            "multi-line preamble before declaration"
        });
    }
    if cross {
        return Some("cross-reference commentary");
    }
    if block.kind == Kind::Line && block.prose.iter().any(|line| justification(line)) {
        return Some("justification prose");
    }
    if block.kind == Kind::Line
        && block.raw.len() == 1
        && declaration
        && block.prose.first().is_some_and(|line| explanatory(line))
    {
        return Some("explanatory preamble");
    }
    let non_empty = block.prose.iter().filter(|line| !line.is_empty()).count();
    if non_empty >= 5 && !declaration && signal {
        return Some("long narrative block");
    }
    if non_empty >= 3 && block.kind == Kind::Line && !declaration && signal {
        return Some("multi-line narrative prose");
    }
    None
}

fn go_doc(block: &Block<'_>) -> bool {
    if block.kind != Kind::Line {
        return false;
    }
    let first = block
        .prose
        .iter()
        .find(|line| !line.is_empty())
        .copied()
        .unwrap_or("");
    let word = first.split_whitespace().next().unwrap_or("");
    let next = block.next.trim();
    if next.starts_with("package ") && first.starts_with("Package ") {
        return true;
    }
    if re!(r"^(?:func|type|var|const)\s+(?:\([^)]*\)\s*)?(\w+)")
        .captures(next)
        .is_some_and(|m| &m[1] == word)
    {
        return true;
    }
    re!(r"^(\w+)\s+").captures(next).is_some_and(|m| {
        &m[1] == word
            && !matches!(
                &m[1],
                "return"
                    | "if"
                    | "for"
                    | "switch"
                    | "case"
                    | "default"
                    | "go"
                    | "select"
                    | "defer"
                    | "else"
                    | "break"
                    | "continue"
                    | "goto"
                    | "package"
                    | "import"
                    | "map"
                    | "chan"
                    | "range"
            )
    })
}

fn declaration(language: Language, next: &str) -> bool {
    let generic = re!(
        r"^\s*(?:export\s+)?(?:async\s+)?(?:const|let|var|function|class|type|interface|enum|abstract\s+class)\s+|^\s*export\s+default\b"
    );
    if generic.is_match(next) {
        return true;
    }
    match language {
        Language::Python => re!(r"^\s*(?:async\s+def|def|class)\s+").is_match(next),
        Language::Go => re!(r"^\s*(?:func|type|var|const|import)\b").is_match(next),
        Language::Rust => re!(r"^\s*(?:pub\s+)?(?:async\s+)?(?:fn|struct|enum|trait|impl|const|static|type|mod)\s+").is_match(next),
        Language::Ruby => re!(r"^\s*(?:class|module|def)\s+").is_match(next),
        Language::Java => re!(r"^\s*(?:public|private|protected|static|final|abstract|sealed|non-sealed|\s)+(?:class|interface|enum|record|@interface|\w[^(){};=]*\s+\w+\s*\()|^\s*(?:class|interface|enum|record|@interface)\s+").is_match(next),
        Language::CSharp => re!(r"^\s*(?:\[[^\]]*\]\s*)*(?:(?:public|private|protected|internal|static|async|sealed|abstract|virtual|override|partial|readonly|extern|unsafe|file|new)\s+)+(?:class|interface|struct|record|enum|[\w<>\[\],.?]+\s+\w+)|^\s*(?:class|interface|struct|record|enum|namespace)\s+").is_match(next),
        Language::Php => re!(r"^\s*(?:(?:public|private|protected|static|final|abstract|readonly)\s+)*(?:function|class|interface|trait|enum|const)\s+").is_match(next),
        Language::Scala => re!(r"^\s*(?:(?:private|protected|final|sealed|abstract|case|opaque|inline|open|lazy|override|given)\s+)*(?:def|val|var|class|object|trait|enum|type|extension|given)\b").is_match(next),
        Language::TypeScript | Language::JavaScript => re!(r"^\s*(?:readonly\s+|static\s+|public\s+|private\s+|protected\s+|abstract\s+|override\s+)*[\w$]+\??\s*:").is_match(next),
        Language::Cpp => false,
    }
}
