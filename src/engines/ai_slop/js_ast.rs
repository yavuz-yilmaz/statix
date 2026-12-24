use std::collections::BTreeMap;

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    Argument, ArrowFunctionExpression, BlockStatement, CallExpression, CatchClause, Declaration,
    ExportDefaultDeclaration, ExportDefaultDeclarationKind, ExportNamedDeclaration, Expression,
    FormalParameters, Function, FunctionBody, ObjectPropertyKind, PropertyKey, ReturnStatement,
    Statement, SwitchCase, TSType, TryStatement, VariableDeclarator,
};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType, Span};
use oxc_syntax::{operator::LogicalOperator, scope::ScopeFlags};

use crate::model::{Diagnostic, Severity, SourceFile};

use super::{contains_name, finding, is_non_production, lex::Source};

#[derive(Default)]
pub(super) struct ExportedTypes {
    declarations: Vec<DeclarationSite>,
}

struct DeclarationSite {
    signature: String,
    name: String,
    line: usize,
    position: usize,
}

impl ExportedTypes {
    // Resolve exports in file order, inserting duplicate warnings at the
    // original AST visit positions even when files were parsed in parallel.
    pub(super) fn append_findings<'a>(
        self,
        file: &'a SourceFile,
        findings: Vec<Diagnostic>,
        seen: &mut BTreeMap<String, &'a str>,
        out: &mut Vec<Diagnostic>,
    ) {
        let mut findings = findings.into_iter();
        let mut emitted = 0;
        for site in self.declarations {
            let previous = *seen.entry(site.signature).or_insert(&file.path);
            if previous != file.path {
                out.extend(findings.by_ref().take(site.position - emitted));
                emitted = site.position;
                let name = site.name;
                out.push(finding(file, "duplicate-type-declaration", Severity::Warning, site.line, 0,
                    format!("Exported type '{name}' duplicates an existing declaration"),
                    format!("Reuse or import the existing type from {previous} instead of re-declaring the same shape in another file."), false));
            }
        }
        out.extend(findings);
    }
}

/// Returns false when the caller should use the line-based fallback.
pub(super) fn run(
    source: &Source<'_>,
    exports: &mut ExportedTypes,
    out: &mut Vec<Diagnostic>,
) -> bool {
    if is_non_production(&source.file.path) {
        return false;
    }
    let Ok(source_type) = SourceType::from_path(&source.file.path) else {
        return false;
    };
    let allocator = Allocator::default();
    let result = Parser::new(&allocator, source.raw(), source_type).parse();
    if result.panicked {
        return false;
    }
    let mut visitor = Detector {
        source,
        exports,
        out,
        typescript: source_type.is_typescript(),
    };
    visitor.visit_program(&result.program);
    true
}

struct Detector<'a, 'source> {
    source: &'a Source<'source>,
    exports: &'a mut ExportedTypes,
    out: &'a mut Vec<Diagnostic>,
    typescript: bool,
}

impl<'arena> Visit<'arena> for Detector<'_, '_> {
    fn visit_function_body(&mut self, body: &FunctionBody<'arena>) {
        self.check_unreachable(&body.statements);
        walk::walk_function_body(self, body);
    }

    fn visit_block_statement(&mut self, block: &BlockStatement<'arena>) {
        self.check_unreachable(&block.body);
        walk::walk_block_statement(self, block);
    }

    fn visit_switch_case(&mut self, case: &SwitchCase<'arena>) {
        self.check_unreachable(&case.consequent);
        walk::walk_switch_case(self, case);
    }

    fn visit_try_statement(&mut self, statement: &TryStatement<'arena>) {
        if let Some(handler) = statement.handler.as_ref() {
            if statement.finalizer.is_none()
                && let Some(binding) = handler
                    .param
                    .as_ref()
                    .and_then(|param| param.pattern.get_identifier_name())
                && let [only] = handler.body.body.as_slice()
                && rethrows(only, binding.as_str())
            {
                self.warn(handler.span, "redundant-try-catch",
                    "Catch block only rethrows the same error",
                    "Remove the try/catch or add useful context, cleanup, or recovery. Rethrowing unchanged errors is usually defensive agent noise.");
            }
            self.catch_fallbacks(handler);
        }
        walk::walk_try_statement(self, statement);
    }

    fn visit_return_statement(&mut self, statement: &ReturnStatement<'arena>) {
        if let Some(expression) = statement.argument.as_ref() {
            self.expression_fallback(statement.span, expression);
        }
        walk::walk_return_statement(self, statement);
    }

    fn visit_variable_declarator(&mut self, declaration: &VariableDeclarator<'arena>) {
        if let Some(expression) = declaration.init.as_ref() {
            self.expression_fallback(declaration.span, expression);
        }
        walk::walk_variable_declarator(self, declaration);
    }

    fn visit_function(&mut self, function: &Function<'arena>, flags: ScopeFlags) {
        if self.typescript
            && let Some(body) = function.body.as_ref()
        {
            self.parameter_coercions(&function.params, body);
        }
        walk::walk_function(self, function, flags);
    }

    fn visit_arrow_function_expression(&mut self, function: &ArrowFunctionExpression<'arena>) {
        if self.typescript {
            self.parameter_coercions(&function.params, &function.body);
        }
        walk::walk_arrow_function_expression(self, function);
    }

    fn visit_export_named_declaration(&mut self, item: &ExportNamedDeclaration<'arena>) {
        if self.typescript {
            match item.declaration.as_ref() {
                Some(Declaration::TSTypeAliasDeclaration(declaration)) => {
                    self.exported_type(item.span, declaration.id.name.as_str())
                }
                Some(Declaration::TSInterfaceDeclaration(declaration)) => {
                    self.exported_type(item.span, declaration.id.name.as_str())
                }
                _ => {}
            }
        }
        walk::walk_export_named_declaration(self, item);
    }

    fn visit_export_default_declaration(&mut self, item: &ExportDefaultDeclaration<'arena>) {
        if self.typescript
            && let ExportDefaultDeclarationKind::TSInterfaceDeclaration(declaration) =
                &item.declaration
        {
            self.exported_type(item.span, declaration.id.name.as_str());
        }
        walk::walk_export_default_declaration(self, item);
    }
}

impl Detector<'_, '_> {
    fn raw(&self, span: Span) -> &str {
        span.source_text(self.source.raw())
    }

    fn line(&self, span: Span) -> usize {
        self.source
            .starts
            .partition_point(|&offset| offset <= span.start as usize)
    }

    fn warn(
        &mut self,
        span: Span,
        rule: &str,
        message: impl Into<String>,
        help: impl Into<String>,
    ) {
        self.out.push(finding(
            self.source.file,
            rule,
            Severity::Warning,
            self.line(span),
            0,
            message,
            help,
            false,
        ));
    }

    fn check_unreachable(&mut self, statements: &[Statement<'_>]) {
        let mut terminated = false;
        for stmt in statements {
            if !terminated {
                terminated = matches!(
                    stmt,
                    Statement::ReturnStatement(_)
                        | Statement::ThrowStatement(_)
                        | Statement::BreakStatement(_)
                        | Statement::ContinueStatement(_)
                );
                continue;
            }
            // Hoisted functions and erased declarations don't execute at this point.
            if matches!(
                stmt,
                Statement::EmptyStatement(_)
                    | Statement::FunctionDeclaration(_)
                    | Statement::TSTypeAliasDeclaration(_)
                    | Statement::TSInterfaceDeclaration(_)
            ) || stmt.as_declaration().is_some_and(Declaration::declare)
                || matches!(stmt, Statement::TSImportEqualsDeclaration(d) if d.import_kind.is_type())
            {
                continue;
            }
            self.warn(
                stmt.span(),
                "unreachable-code",
                super::UNREACHABLE_MESSAGE,
                super::UNREACHABLE_HELP,
            );
            break;
        }
    }

    fn exported_type(&mut self, span: Span, name: &str) {
        let signature = re!(r"\b(?:export|declare)\b")
            .replace_all(self.raw(span), "")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        self.exports.declarations.push(DeclarationSite {
            signature,
            name: name.to_owned(),
            line: self.line(span),
            position: self.out.len(),
        });
    }

    fn context_signal(&self, span: Span) -> bool {
        let line = self.line(span) - 1;
        let start = self.source.starts[line.saturating_sub(4)];
        let end = self
            .source
            .starts
            .get(line + 1)
            .copied()
            .unwrap_or(self.source.raw().len());
        re!(r"(?i)\b(?:fallback|direct\s+api|just in case|should never happen|impossible|missing|not provided|doesn'?t provide|caller\s+doesn'?t\s+provide|failed|failure|invalid|no diagnostics|no results|no files|empty diagnostics|empty results|empty files)\b")
            .is_match(&self.source.raw()[start..end])
    }

    fn expression_fallback(&mut self, span: Span, expression: &Expression<'_>) {
        if self.is_fallback(expression) && self.context_signal(span) {
            self.warn(span, "hidden-fallback",
                "Fallback turns missing, failed, or impossible state into a safe-looking value",
                "Handle the missing input explicitly: require the value, return a typed error, or name the conservative estimate so callers know it is not authoritative.");
        }
    }

    fn is_fallback(&self, expression: &Expression<'_>) -> bool {
        match expression {
            Expression::LogicalExpression(logical) => {
                if !matches!(
                    logical.operator,
                    LogicalOperator::Or | LogicalOperator::Coalesce
                ) || !safe_default(&logical.right)
                    || process_env_access(&logical.left)
                {
                    return false;
                }
                if let Expression::StringLiteral(literal) = &logical.right
                    && !re!(r"(?i)^(?:ok|okay|success|succeeded|passed?|valid|healthy|done|ready|active|enabled|true|yes|good|online|live)$").is_match(literal.value.as_str())
                {
                    return false;
                }
                default_name(&logical.right)
                    || self.names_failure(logical.left.span())
                    || self.names_failure(logical.span)
            }
            Expression::CallExpression(call) => {
                static_member(&call.callee, "Math", &["min", "max"])
                    && call.arguments.len() >= 2
                    && call
                        .arguments
                        .iter()
                        .any(|arg| matches!(arg, Argument::NumericLiteral(_)))
                    && call
                        .arguments
                        .iter()
                        .any(|arg| self.names_failure(arg.span()))
            }
            _ => false,
        }
    }

    fn names_failure(&self, span: Span) -> bool {
        let text = self.raw(span);
        let compact: String = text
            .bytes()
            .filter(u8::is_ascii_alphanumeric)
            .map(|byte| byte.to_ascii_lowercase() as char)
            .collect();
        re!(r"count|diagnostic|file|sourcefile|result|error|failure|failed|invalid|missing|state|status|success|response|output|input").is_match(&compact)
            || re!(r"(?i)\btotal\b").is_match(text)
    }

    fn catch_fallbacks(&mut self, clause: &CatchClause<'_>) {
        if !clause.body.body.iter().any(|stmt| matches!(stmt, Statement::ReturnStatement(_)))
            || re!(r"\b(?:throw|console\.(?:debug|info|warn|warning|error|log)|(?:logger|log)\.(?:debug|info|warn|warning|error|exception|log))\b").is_match(self.raw(clause.body.span))
        {
            return;
        }
        let binding = clause
            .param
            .as_ref()
            .and_then(|param| param.pattern.get_identifier_name());
        let context = self.context_signal(clause.span);
        for statement in &clause.body.body {
            let Statement::ReturnStatement(statement) = statement else {
                continue;
            };
            let Some(expression) = statement.argument.as_ref() else {
                continue;
            };
            let fallback = self.is_fallback(expression);
            if !(fallback || safe_default(expression))
                || !(fallback || context || default_name(expression) || success_object(expression))
                || binding.is_some_and(|binding| {
                    contains_name(self.raw(expression.span()), binding.as_str())
                })
            {
                continue;
            }
            self.warn(statement.span, "hidden-fallback",
                "Catch returns a safe-looking fallback without surfacing the failure",
                "Log or return the failure explicitly, rethrow with context, or make the fallback an intentional typed outcome.");
        }
    }

    fn parameter_coercions(&mut self, params: &FormalParameters<'_>, body: &FunctionBody<'_>) {
        let types: BTreeMap<_, _> = params
            .items
            .iter()
            .filter_map(|parameter| {
                let pattern = &parameter.pattern;
                let name = pattern.get_identifier_name()?.as_str();
                let ty = &pattern.type_annotation.as_ref()?.type_annotation;
                match ty {
                    TSType::TSStringKeyword(_) => Some((name, ("string", "String"))),
                    TSType::TSNumberKeyword(_) => Some((name, ("number", "Number"))),
                    TSType::TSBooleanKeyword(_) => Some((name, ("boolean", "Boolean"))),
                    _ => None,
                }
            })
            .collect();

        if !types.is_empty() {
            Coercions {
                parent: self,
                types,
            }
            .visit_function_body(body);
        }
    }
}

struct Coercions<'a, 'b, 'source, 'arena> {
    parent: &'a mut Detector<'b, 'source>,
    types: BTreeMap<&'arena str, (&'static str, &'static str)>,
}

impl<'arena> Visit<'arena> for Coercions<'_, '_, '_, 'arena> {
    fn visit_function(&mut self, _: &Function<'arena>, _: ScopeFlags) {}

    fn visit_arrow_function_expression(&mut self, _: &ArrowFunctionExpression<'arena>) {}

    fn visit_call_expression(&mut self, call: &CallExpression<'arena>) {
        if let Expression::Identifier(callee) = &call.callee
            && let Some(Argument::Identifier(argument)) = call.arguments.first()
            && let Some(&(kind, constructor)) = self.types.get(argument.name.as_str())
            && callee.name == constructor
        {
            self.parent.warn(call.span, "redundant-type-coercion",
                format!("Parameter '{}' is already typed as {kind} but is coerced again", argument.name),
                "Trust the typed boundary or validate unknown input before this function. Re-coercing already typed parameters is usually defensive agent noise.");
        }
        walk::walk_call_expression(self, call);
    }
}

fn rethrows(statement: &Statement<'_>, binding: &str) -> bool {
    match statement {
        Statement::ThrowStatement(statement) => is_identifier(&statement.argument, binding),
        Statement::ReturnStatement(statement) => {
            let Some(Expression::CallExpression(call)) = statement.argument.as_ref() else {
                return false;
            };
            static_member(&call.callee, "Promise", &["reject"])
                && matches!(call.arguments.as_slice(), [Argument::Identifier(argument)] if argument.name == binding)
        }
        _ => false,
    }
}

fn is_identifier(expression: &Expression<'_>, expected: &str) -> bool {
    matches!(expression, Expression::Identifier(identifier) if identifier.name == expected)
}

fn static_member(expression: &Expression<'_>, receiver: &str, properties: &[&str]) -> bool {
    matches!(expression, Expression::StaticMemberExpression(expression)
        if is_identifier(&expression.object, receiver) && properties.contains(&expression.property.name.as_str()))
}

fn process_env_access(expression: &Expression<'_>) -> bool {
    match expression {
        Expression::StaticMemberExpression(member) => {
            static_member(&member.object, "process", &["env"])
        }
        Expression::ComputedMemberExpression(member) => {
            static_member(&member.object, "process", &["env"])
        }
        _ => false,
    }
}

fn safe_default(expression: &Expression<'_>) -> bool {
    match expression {
        Expression::NumericLiteral(_)
        | Expression::BooleanLiteral(_)
        | Expression::StringLiteral(_)
        | Expression::NullLiteral(_) => true,
        Expression::Identifier(identifier) => {
            identifier.name == "undefined" || default_name(expression)
        }
        Expression::ArrayExpression(array) => array.elements.is_empty(),
        Expression::ObjectExpression(object) => {
            object.properties.is_empty() || success_object(expression)
        }
        _ => false,
    }
}

fn default_name(expression: &Expression<'_>) -> bool {
    matches!(expression, Expression::Identifier(identifier) if
        re!(r"(?i)^(?:default(?:value|result|count)?|fallback(?:value|result|count)?|empty(?:result|response|list|array)?|success(?:result|response)?|ok(?:result|response)?)$").is_match(identifier.name.as_str()))
}

fn success_object(expression: &Expression<'_>) -> bool {
    let Expression::ObjectExpression(object) = expression else {
        return false;
    };
    object.properties.iter().any(|property| {
        let ObjectPropertyKind::ObjectProperty(property) = property else {
            return false;
        };
        if property.computed || property.shorthand || property.method {
            return false;
        }
        let name = match &property.key {
            PropertyKey::StaticIdentifier(key) => key.name.as_str(),
            PropertyKey::StringLiteral(key) => key.value.as_str(),
            _ => return false,
        };
        if !re!(r"(?i)^(?:ok|success|status)$").is_match(name) {
            return false;
        }
        match &property.value {
            Expression::BooleanLiteral(value) => value.value,
            Expression::StringLiteral(value) => {
                re!(r"(?i)^(?:true|ok|success)$").is_match(value.value.as_str())
            }
            _ => false,
        }
    })
}

#[cfg(test)]
mod tests {
    use crate::model::{Language, SourceFile};

    use super::{ExportedTypes, Source, run};

    fn unreachable_lines(text: &str) -> Vec<usize> {
        let file = SourceFile {
            path: "src/app.ts".into(),
            language: Language::TypeScript,
            text: text.into(),
        };
        let mut findings = Vec::new();
        assert!(run(
            &Source::new(&file),
            &mut ExportedTypes::default(),
            &mut findings
        ));
        findings
            .iter()
            .filter(|d| d.rule == "ai-slop/unreachable-code")
            .map(|d| d.line)
            .collect()
    }

    #[test]
    fn reports_first_dead_statement_at_its_start_across_formatting_changes() {
        for (body, line) in [
            ("return value;\n\ndead();", 4),
            ("return value;\n// comment\ndead();", 4),
            ("return value\ndead()", 3),
            ("return {\n value,\n};\ndead(\n value\n);", 5),
            ("throw new Error(\n message\n);\ndead();", 5),
            ("return;\ndead();\nmore();\nthrow err;\nlast();", 3),
            ("return; dead();", 2),
        ] {
            assert_eq!(
                unreachable_lines(&format!("function f() {{\n{body}\n}}")),
                [line],
                "{body}"
            );
        }
    }

    #[test]
    fn block_and_case_terminators_are_local_to_their_statement_list() {
        let code = "while (ready) {
            if (done) { break; dead(); }
            continue;
            dead();
        }
        switch (x) {
            case 1: break;
                dead();
            case 2: live(); break;
            default: live();
        }
        live();";
        let mut lines = unreachable_lines(code);
        lines.sort_unstable();
        assert_eq!(lines, [2, 4, 8]);
    }

    #[test]
    fn skips_hoisted_functions_empty_statements_and_types() {
        assert!(unreachable_lines("function f() { return foo(); function foo() {} }").is_empty());
        let code = "function f() {
            return;
            ;
            function foo() {}
            type T = number;
            interface Item { value: T }
            enum State { Ready }
            dead();
        }";
        assert_eq!(unreachable_lines(code), [7]);
    }

    #[test]
    fn guarded_returns_and_finalizers_do_not_terminate_the_outer_list() {
        let code = "function f() {
            if (ready) return value;
            live();
            try { return work(); }
            catch (err) { recover(err); }
            finally { cleanup(); }
            live();
        }";
        assert!(unreachable_lines(code).is_empty());
    }

    #[test]
    fn engine_selects_one_unreachable_check_per_file() {
        use crate::{config::Config, engines::Context, model::Severity};
        let dir = tempfile::tempdir().unwrap();
        let files = [
            ("src/app.js", Language::JavaScript, "}"),
            ("scripts/demo.ts", Language::TypeScript, "}"),
            ("src/broken.ts", Language::TypeScript, "} const ="),
            ("src/app.cs", Language::CSharp, "}"),
            ("src/app.cpp", Language::Cpp, "}"),
        ]
        .map(|(path, language, end)| SourceFile {
            path: path.into(),
            language,
            text: format!("function f() {{\nreturn;\ndead();\n{end}"),
        });
        let result = super::super::run(&Context {
            root: dir.path(),
            config: &Config::default(),
            files: &files,
            project_files: &files,
            test_files: &[],
            candidates: &[],
            project_candidates: &[],
            full_scan: true,
            jvm_security: false,
        });
        for file in files {
            let warnings: Vec<_> = result
                .diagnostics
                .iter()
                .filter(|d| d.file_path == file.path && d.rule == "ai-slop/unreachable-code")
                .collect();
            assert_eq!(warnings.len(), 1, "{}", file.path);
            let warning = warnings[0];
            assert_eq!(warning.line, 3);
            assert_eq!(warning.severity, Severity::Warning);
            assert_eq!(warning.category, "AI Slop");
            assert!(!warning.fixable);
        }
    }

    #[test]
    fn distinguishes_nested_functions_multiline_fallbacks_and_finalizers() {
        let file = SourceFile {
            path: "src/analysis.ts".into(),
            language: Language::TypeScript,
            text: "function summarize(count: number, title: string) {\n\
                const nested = (count: unknown) => Number(count);\n\
                const titleString = String(title);\n\
                // Missing count fallback\n\
                const countOrZero = count\n\
                    ?? 0;\n\
                try { return countOrZero; }\n\
                catch (error) { throw error; }\n\
                try { return nested(titleString); }\n\
                catch (error) { throw error; }\n\
                finally { cleanup(); }\n\
                return process.env.status || 'ok';\n\
            }\n\
            const safe = (ready: boolean) => Boolean(ready);\n\
            "
            .into(),
        };
        let mut findings = Vec::new();
        run(
            &Source::new(&file),
            &mut ExportedTypes::default(),
            &mut findings,
        );
        let mut actual: Vec<_> = findings.iter().map(|d| (d.rule.as_str(), d.line)).collect();
        actual.sort_unstable();
        assert_eq!(
            actual,
            [
                ("ai-slop/hidden-fallback", 5),
                ("ai-slop/redundant-try-catch", 8),
                ("ai-slop/redundant-type-coercion", 3),
                ("ai-slop/redundant-type-coercion", 14),
            ]
        );
    }

    #[test]
    fn flags_only_top_level_fallback_return_in_the_catch() {
        let file = SourceFile {
            path: "src/scan.ts".into(),
            language: Language::TypeScript,
            text: "async function inspect() {\n\
                try { return await inspectRemote(); }\n\
                catch (failure) {\n\
                    const logSuccess = () => { return { success: true }; };\n\
                    if (needsImmediateExit()) return mapFailure(failure);\n\
                    return { status: 'ok', records: [] };\n\
                }\n\
            }\n\
            "
            .into(),
        };
        let mut findings = Vec::new();
        run(
            &Source::new(&file),
            &mut ExportedTypes::default(),
            &mut findings,
        );
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].line, 6);
        assert_eq!(findings[0].rule, "ai-slop/hidden-fallback");
    }

    #[test]
    fn detects_duplicate_exported_types_across_files_including_multiline_types() {
        let file = |path: &str| SourceFile {
            path: path.into(),
            language: Language::TypeScript,
            text: "export type Foo<T = number> =\n  | T\n  | { fallback: T };\n".into(),
        };
        let files = [file("src/first.ts"), file("src/second.ts")];
        let mut findings = Vec::new();
        let mut seen = Default::default();
        for file in &files {
            let mut exports = ExportedTypes::default();
            let mut local = Vec::new();
            run(&Source::new(file), &mut exports, &mut local);
            exports.append_findings(file, local, &mut seen, &mut findings);
        }
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].line, 1);
        assert_eq!(findings[0].rule, "ai-slop/duplicate-type-declaration");
        assert!(findings[0].help.contains("src/first.ts"));
    }
}
