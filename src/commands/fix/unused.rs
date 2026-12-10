use std::collections::{BTreeMap, BTreeSet};

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    ArrayExpressionElement, BindingIdentifier, ClassElement, Declaration, Expression,
    IdentifierName, IdentifierReference, ObjectPropertyKind, Program, Statement,
};
use oxc_ast_visit::Visit;
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType, Span};

use crate::engines::{Context, lint};
use crate::model::{Diagnostic, Language, SourceFile};
use crate::scan::Prepared;

pub(super) fn lint_findings(prepared: &Prepared) -> Vec<Diagnostic> {
    let files: Vec<_> = prepared
        .scope
        .files
        .iter()
        .filter(|file| is_js(file.language))
        .cloned()
        .collect();
    if files.is_empty() {
        return Vec::new();
    }
    let mut config = prepared.config.clone();
    config.lint.typecheck = false;
    config.lint.expo_doctor = false;
    let context = Context {
        root: &prepared.root,
        config: &config,
        files: &files,
        test_files: &[],
        project_files: &prepared.scope.project_files,
        candidates: &prepared.scope.candidates,
        project_candidates: &prepared.scope.project_candidates,
        full_scan: prepared.mode == crate::discovery::Mode::Full,
        jvm_security: false,
    };
    lint::run(&context)
        .diagnostics
        .into_iter()
        .filter(|d| d.rule.ends_with("/no-unused-vars"))
        .collect()
}

fn is_js(language: Language) -> bool {
    matches!(language, Language::JavaScript | Language::TypeScript)
}

pub(super) fn revise(source: &SourceFile, updated: String, findings: &[&Diagnostic]) -> String {
    if !is_js(source.language) || crate::scan::contains_ignore_marker(&source.text) {
        return updated;
    }
    let findings: Vec<_> = findings
        .iter()
        .filter_map(|diagnostic| issue(diagnostic))
        .collect();
    if findings.is_empty() {
        return updated;
    }
    let Ok(source_type) = SourceType::from_path(&source.path) else {
        return updated;
    };
    let arena = Allocator::default();
    let original = Parser::new(&arena, &source.text, source_type).parse();
    if original.panicked || !original.errors.is_empty() {
        return updated;
    }
    let before = declarations(&original.program);
    let accepted: BTreeMap<_, _> = findings
        .into_iter()
        .filter_map(|(name, line, exported)| {
            let [candidate] = before.get(name)?.as_slice() else {
                return None;
            };
            let start = line_at(&source.text, candidate.declaration.start);
            let end = line_at(&source.text, candidate.declaration.end);
            (exported == candidate.exported && (line == 0 || (start..=end).contains(&line)))
                .then_some((name, exported))
        })
        .collect();
    if accepted.is_empty() {
        return updated;
    }

    let modified = Parser::new(&arena, &updated, source_type).parse();
    if modified.panicked || !modified.errors.is_empty() {
        return updated;
    }
    let candidates = declarations(&modified.program);
    let mut references = References::default();
    references.visit_program(&modified.program);
    let mut edits = Vec::new();
    for (name, exported) in accepted {
        let Some([item]) = candidates.get(name).map(Vec::as_slice) else {
            continue;
        };
        if item.exported != exported {
            continue;
        }
        let outside = references.positions.get(name).is_some_and(|spans| {
            spans
                .iter()
                .any(|offset| !(item.statement.start..item.statement.end).contains(offset))
        });
        if outside && exported {
            let start = item.statement.start as usize;
            let end = item.declaration.start as usize;
            if updated[start..end].trim() == "export" {
                edits.push(start..end);
            }
        } else if !outside && item.can_remove {
            edits.push(removal_range(&updated, item.statement));
        }
    }
    if edits.is_empty() {
        return updated;
    }
    edits.sort_unstable_by_key(|range| std::cmp::Reverse(range.start));
    let mut output = updated.clone();
    let mut boundary = output.len();
    for range in edits {
        if range.end <= boundary {
            boundary = range.start;
            output.replace_range(range, "");
        }
    }
    if output.trim().is_empty() {
        output = "\n".into();
    }
    let verification = Parser::new(&arena, &output, source_type).parse();
    if verification.panicked || !verification.errors.is_empty() {
        return updated;
    }
    output
}

fn issue(diagnostic: &Diagnostic) -> Option<(&str, usize, bool)> {
    let message = diagnostic.message.as_str();
    let (name, exported) = match diagnostic.rule.as_str() {
        "knip/exports" => (message.strip_prefix("Unused export: ")?, true),
        "knip/types" => (message.strip_prefix("Unused type: ")?, true),
        rule if rule.ends_with("/no-unused-vars") => {
            let (_, rest) = message.split_once('\'')?;
            let (name, _) = rest.split_once('\'')?;
            (name, false)
        }
        _ => return None,
    };
    (!name.starts_with('_')).then_some((name, diagnostic.line, exported))
}

struct Binding {
    declaration: Span,
    statement: Span,
    exported: bool,
    can_remove: bool,
}

fn declarations<'a>(program: &'a Program<'a>) -> BTreeMap<&'a str, Vec<Binding>> {
    let mut names = BTreeMap::<_, Vec<_>>::new();
    for statement in &program.body {
        let (declaration, exported) = match statement {
            Statement::ExportNamedDeclaration(export) => (export.declaration.as_ref(), true),
            _ => (statement.as_declaration(), false),
        };
        let Some(declaration) = declaration else {
            continue;
        };
        let mut add = |name: &'a str, can_remove| {
            names.entry(name).or_default().push(Binding {
                declaration: declaration.span(),
                statement: statement.span(),
                exported,
                can_remove,
            })
        };
        match declaration {
            Declaration::VariableDeclaration(variable) => {
                let single = variable.declarations.len() == 1;
                for binding in &variable.declarations {
                    if let oxc_ast::ast::BindingPatternKind::BindingIdentifier(name) =
                        &binding.id.kind
                    {
                        add(
                            name.name.as_str(),
                            single && binding.init.as_ref().is_none_or(pure),
                        );
                    }
                }
            }
            Declaration::FunctionDeclaration(function) => {
                if let Some(id) = &function.id {
                    add(id.name.as_str(), true);
                }
            }
            Declaration::ClassDeclaration(class) => {
                if let Some(id) = &class.id {
                    add(id.name.as_str(), pure_class(class));
                }
            }
            Declaration::TSTypeAliasDeclaration(alias) => add(alias.id.name.as_str(), true),
            Declaration::TSInterfaceDeclaration(interface) => add(interface.id.name.as_str(), true),
            Declaration::TSEnumDeclaration(enumeration) => {
                add(
                    enumeration.id.name.as_str(),
                    enumeration
                        .body
                        .members
                        .iter()
                        .all(|member| member.initializer.as_ref().is_none_or(pure)),
                );
            }
            _ => {}
        }
    }
    names
}

fn pure(expression: &Expression<'_>) -> bool {
    match expression {
        Expression::NullLiteral(_) | Expression::BooleanLiteral(_) | Expression::NumericLiteral(_)
        | Expression::StringLiteral(_) | Expression::BigIntLiteral(_) | Expression::RegExpLiteral(_)
        | Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_) => true,
        Expression::TemplateLiteral(template) => template.expressions.is_empty(),
        Expression::ParenthesizedExpression(group) => pure(&group.expression),
        Expression::TSAsExpression(group) => pure(&group.expression),
        Expression::TSSatisfiesExpression(group) => pure(&group.expression),
        Expression::TSTypeAssertion(group) => pure(&group.expression),
        Expression::TSNonNullExpression(group) => pure(&group.expression),
        Expression::ArrayExpression(array) => array.elements.iter().all(|element| {
            matches!(element, ArrayExpressionElement::Elision(_))
                || element.as_expression().is_some_and(pure)
        }),
        Expression::ObjectExpression(object) => object.properties.iter().all(|property| {
            matches!(property, ObjectPropertyKind::ObjectProperty(item) if !item.computed && !item.shorthand && pure(&item.value))
        }),
        Expression::ClassExpression(class) => pure_class(class),
        _ => false,
    }
}

fn pure_class(class: &oxc_ast::ast::Class<'_>) -> bool {
    class.super_class.is_none()
        && class.decorators.is_empty()
        && class.body.body.iter().all(|element| match element {
            ClassElement::MethodDefinition(method) => {
                !method.computed && method.decorators.is_empty()
            }
            ClassElement::PropertyDefinition(property) => {
                !property.computed
                    && property.decorators.is_empty()
                    && (!property.r#static || property.value.as_ref().is_none_or(pure))
            }
            _ => false,
        })
}

#[derive(Default)]
struct References {
    positions: BTreeMap<String, BTreeSet<u32>>,
}

impl References {
    fn add(&mut self, name: &str, span: Span) {
        self.positions
            .entry(name.into())
            .or_default()
            .insert(span.start);
    }
}

impl<'a> Visit<'a> for References {
    fn visit_identifier_reference(&mut self, value: &IdentifierReference<'a>) {
        self.add(value.name.as_str(), value.span);
    }

    fn visit_identifier_name(&mut self, value: &IdentifierName<'a>) {
        self.add(value.name.as_str(), value.span);
    }

    fn visit_binding_identifier(&mut self, value: &BindingIdentifier<'a>) {
        self.add(value.name.as_str(), value.span);
    }
}

fn line_at(text: &str, offset: u32) -> usize {
    text.as_bytes()[..offset as usize]
        .iter()
        .filter(|&&byte| byte == b'\n')
        .count()
        + 1
}

fn removal_range(text: &str, span: Span) -> std::ops::Range<usize> {
    let start = span.start as usize;
    let end = span.end as usize;
    let line_start = text[..start].rfind('\n').map_or(0, |offset| offset + 1);
    let line_end = text[end..]
        .find('\n')
        .map_or(text.len(), |offset| end + offset + 1);
    let leading = if text[line_start..start].trim().is_empty() {
        line_start
    } else {
        start
    };
    let trailing = if text[end..line_end].trim().is_empty() {
        line_end
    } else {
        end
    };
    leading..trailing
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EngineName, Severity};

    fn diagnostic(rule: &str, line: usize, message: &str) -> Diagnostic {
        Diagnostic::new(
            EngineName::CodeQuality,
            rule,
            Severity::Warning,
            "a.ts",
            line,
            0,
            message,
            "",
        )
    }

    #[test]
    fn removes_top_level_pure_bindings_but_keeps_effects_and_multi_bindings() {
        let source = SourceFile {
            language: Language::TypeScript,
            path: "a.ts".into(),
            text: "const dead = { value: [1,2] };\nconst effects = sideEffect();\nconst a = 1, b = 2;\n".into(),
        };
        let findings = [
            diagnostic(
                "eslint/no-unused-vars",
                1,
                "Variable 'dead' is declared but never used.",
            ),
            diagnostic(
                "eslint/no-unused-vars",
                2,
                "Variable 'effects' is declared but never used.",
            ),
            diagnostic(
                "eslint/no-unused-vars",
                3,
                "Variable 'a' is declared but never used.",
            ),
        ];
        let references = findings.iter().collect::<Vec<_>>();
        assert_eq!(
            revise(&source, source.text.clone(), &references),
            "const effects = sideEffect();\nconst a = 1, b = 2;\n"
        );
    }

    #[test]
    fn leaves_internal_export_references_after_adjacent_changes() {
        let source = SourceFile {
            language: Language::TypeScript,
            path: "a.ts".into(),
            text:
                "// intro\nexport const used = 3;\nexport function stillNeeded() { return used; }\n"
                    .into(),
        };
        let findings = diagnostic("knip/exports", 2, "Unused export: used");
        let current = source.text.replace("// intro\n", "");
        assert_eq!(
            revise(&source, current, &[&findings]),
            "const used = 3;\nexport function stillNeeded() { return used; }\n"
        );
    }
}
