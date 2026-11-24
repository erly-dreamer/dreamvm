//! Structural-equivalence canonicalisation for [`Module`] values.
//!
//! See [`for_equivalence`] for the public entry point.

use crate::erl_ast::anno::Anno;
use crate::erl_ast::expr::{
    BinElement, Clause, Expr, MapEntry, MapTypeEntry, Qualifier, ReceiveAfter, RecordFieldInit,
};
use crate::erl_ast::form::{Form, FunctionType, Module, RecordFieldDecl};
use crate::erl_ast::type_expr::{FunctionTypeShape, TypeConstraint, TypeExpr};

/// Canonicalise a [`Module`] for structural-equivalence comparison.
///
/// The pretty-printer's round-trip contract is: print a [`Module`] to
/// source, recompile it through OTP, re-parse the result, and the new
/// module is equivalent to the original. This function applies the
/// normalisations that make two [`Module`] values compare equal via
/// [`PartialEq`] when one is the printed-then-reparsed sibling of the
/// other:
///
/// - **Anno erasure.** Every [`Anno`] is replaced with
///   [`Anno::default()`]. The pretty-printer emits no line numbers
///   and OTP assigns its own on recompile.
/// - **Literal canonicalisation.** `Cons` chains of non-negative
///   `Integer` codepoints terminated by `Nil` are collapsed to
///   [`Expr::String`], matching what the printer emits for non-ASCII
///   strings.
/// - **Char canonicalisation.** [`Expr::Char`] and [`TypeExpr::Char`]
///   are collapsed to the integer form, matching how OTP re-parses
///   the pretty-printer's integer output.
/// - **File-form stripping.** [`Form::File`] entries are removed.
///   They carry source-provenance metadata that diverges by compile
///   context (tempfile, installed source, in-memory) and carries no
///   semantic content.
///
/// Returns the canonicalised `Module` by value.
///
/// [`print_module`]: crate::erl_ast::print_module
pub fn for_equivalence(mut module: Module) -> Module {
    // Filter out Form::File before normalising.  The probe writes source to a
    // tmp .erl file, so OTP injects a synthetic File form pointing at the tmp
    // path.  Any -file directives present in the printed source are re-emitted
    // after that injected form.  The original module has only the source's own
    // File forms.  Since the File form is source-provenance metadata rather
    // than semantic content, stripping all File forms from both sides is the
    // cleanest comparison surface.
    module.forms = module
        .forms
        .into_iter()
        .filter(|f| !matches!(f, Form::File { .. }))
        .map(normalise_form)
        .collect();
    module
}

fn normalise_form(form: Form) -> Form {
    match form {
        Form::Module { name, .. } => Form::Module {
            name,
            anno: Anno::default(),
        },
        Form::Export { entries, .. } => Form::Export {
            entries,
            anno: Anno::default(),
        },
        Form::Import {
            module, entries, ..
        } => Form::Import {
            module,
            entries,
            anno: Anno::default(),
        },
        Form::ImportRecord {
            module, entries, ..
        } => Form::ImportRecord {
            module,
            entries,
            anno: Anno::default(),
        },
        Form::ExportRecord { entries, .. } => Form::ExportRecord {
            entries,
            anno: Anno::default(),
        },
        // Form::File is filtered out by for_equivalence before this function
        // is called; this arm is a passthrough for exhaustiveness only.
        Form::File { path, line, .. } => Form::File {
            path,
            line,
            anno: Anno::default(),
        },
        Form::Behaviour {
            name,
            attribute_atom,
            ..
        } => Form::Behaviour {
            name,
            attribute_atom,
            anno: Anno::default(),
        },
        Form::Compile { options, .. } => Form::Compile {
            options,
            anno: Anno::default(),
        },
        Form::Record { name, fields, .. } => Form::Record {
            name,
            fields: fields
                .into_iter()
                .map(normalise_record_field_decl)
                .collect(),
            anno: Anno::default(),
        },
        Form::NativeRecord { name, fields, .. } => Form::NativeRecord {
            name,
            fields: fields
                .into_iter()
                .map(normalise_record_field_decl)
                .collect(),
            anno: Anno::default(),
        },
        Form::Type {
            kind,
            name,
            params,
            body,
            ..
        } => Form::Type {
            kind,
            name,
            params,
            body: normalise_type_expr(body),
            anno: Anno::default(),
        },
        Form::Spec {
            target,
            name,
            arity,
            clauses,
            ..
        } => Form::Spec {
            target,
            name,
            arity,
            clauses: clauses.into_iter().map(normalise_function_type).collect(),
            anno: Anno::default(),
        },
        Form::Function {
            name,
            arity,
            clauses,
            ..
        } => Form::Function {
            name,
            arity,
            clauses: clauses.into_iter().map(normalise_clause).collect(),
            anno: Anno::default(),
        },
        Form::WildAttribute { name, value, .. } => Form::WildAttribute {
            name,
            value,
            anno: Anno::default(),
        },
        Form::Eof { .. } => Form::Eof {
            anno: Anno::default(),
        },
    }
}

fn normalise_record_field_decl(f: RecordFieldDecl) -> RecordFieldDecl {
    RecordFieldDecl {
        name: f.name,
        default: f.default.map(normalise_record_field_init),
        field_type: f.field_type.map(normalise_type_expr),
        anno: Anno::default(),
    }
}

fn normalise_record_field_init(init: RecordFieldInit) -> RecordFieldInit {
    RecordFieldInit {
        name: init.name,
        value: normalise_expr(init.value),
        anno: Anno::default(),
    }
}

fn normalise_function_type(ft: FunctionType) -> FunctionType {
    FunctionType {
        args: ft.args.into_iter().map(normalise_type_expr).collect(),
        result: normalise_type_expr(ft.result),
        constraints: ft
            .constraints
            .into_iter()
            .map(normalise_type_constraint)
            .collect(),
        anno: Anno::default(),
    }
}

fn normalise_type_constraint(c: TypeConstraint) -> TypeConstraint {
    TypeConstraint {
        name: c.name,
        args: c.args.into_iter().map(normalise_type_expr).collect(),
        anno: Anno::default(),
    }
}

fn normalise_type_expr(te: TypeExpr) -> TypeExpr {
    match te {
        TypeExpr::Var { name, .. } => TypeExpr::Var {
            name,
            anno: Anno::default(),
        },
        TypeExpr::Atom { value, .. } => TypeExpr::Atom {
            value,
            anno: Anno::default(),
        },
        TypeExpr::Integer { value, .. } => TypeExpr::Integer {
            value,
            anno: Anno::default(),
        },
        // Same collapse as Expr::Char -> Expr::Integer above: erl_pp emits
        // char literals in type positions as bare integers, so after re-parse
        // they arrive as TypeExpr::Integer. Both sides must normalise to the
        // same form for PartialEq to report them as equivalent.
        TypeExpr::Char { value, .. } => TypeExpr::Integer {
            value: value as i64,
            anno: Anno::default(),
        },
        TypeExpr::BigInteger { value, .. } => TypeExpr::BigInteger {
            value,
            anno: Anno::default(),
        },
        TypeExpr::Range { low, high, .. } => TypeExpr::Range {
            low: Box::new(normalise_type_expr(*low)),
            high: Box::new(normalise_type_expr(*high)),
            anno: Anno::default(),
        },
        TypeExpr::Binary {
            base_size, unit, ..
        } => TypeExpr::Binary {
            base_size: Box::new(normalise_type_expr(*base_size)),
            unit: Box::new(normalise_type_expr(*unit)),
            anno: Anno::default(),
        },
        TypeExpr::Union { variants, .. } => TypeExpr::Union {
            variants: variants.into_iter().map(normalise_type_expr).collect(),
            anno: Anno::default(),
        },
        TypeExpr::Annotated { name, body, .. } => TypeExpr::Annotated {
            name,
            body: Box::new(normalise_type_expr(*body)),
            anno: Anno::default(),
        },
        TypeExpr::Tuple { elements, .. } => TypeExpr::Tuple {
            elements: elements.into_iter().map(normalise_type_expr).collect(),
            anno: Anno::default(),
        },
        TypeExpr::Map { entries, .. } => TypeExpr::Map {
            entries: entries.into_iter().map(normalise_map_type_entry).collect(),
            anno: Anno::default(),
        },
        TypeExpr::Record {
            name,
            field_overrides,
            ..
        } => TypeExpr::Record {
            name,
            field_overrides: field_overrides
                .into_iter()
                .map(normalise_map_type_entry)
                .collect(),
            anno: Anno::default(),
        },
        TypeExpr::List {
            element, list_kind, ..
        } => TypeExpr::List {
            element: Box::new(normalise_type_expr(*element)),
            list_kind,
            anno: Anno::default(),
        },
        TypeExpr::Call {
            module, name, args, ..
        } => TypeExpr::Call {
            module,
            name,
            args: args.into_iter().map(normalise_type_expr).collect(),
            anno: Anno::default(),
        },
        TypeExpr::Fun { spec, .. } => TypeExpr::Fun {
            spec: match spec {
                FunctionTypeShape::Any => FunctionTypeShape::Any,
                FunctionTypeShape::AnyArity { result } => FunctionTypeShape::AnyArity {
                    result: Box::new(normalise_type_expr(*result)),
                },
                FunctionTypeShape::Fixed { args, result } => FunctionTypeShape::Fixed {
                    args: args.into_iter().map(normalise_type_expr).collect(),
                    result: Box::new(normalise_type_expr(*result)),
                },
            },
            anno: Anno::default(),
        },
    }
}

fn normalise_map_type_entry(e: MapTypeEntry) -> MapTypeEntry {
    MapTypeEntry {
        kind: e.kind,
        key: normalise_type_expr(e.key),
        value: normalise_type_expr(e.value),
        anno: Anno::default(),
    }
}

fn normalise_clause(c: Clause) -> Clause {
    Clause {
        patterns: c.patterns.into_iter().map(normalise_expr).collect(),
        guards: c
            .guards
            .into_iter()
            .map(|g| g.into_iter().map(normalise_expr).collect())
            .collect(),
        body: c.body.into_iter().map(normalise_expr).collect(),
        anno: Anno::default(),
    }
}

fn normalise_map_entry(e: MapEntry) -> MapEntry {
    MapEntry {
        kind: e.kind,
        key: normalise_expr(e.key),
        value: normalise_expr(e.value),
        anno: Anno::default(),
    }
}

fn normalise_bin_element(el: BinElement) -> BinElement {
    BinElement {
        value: Box::new(normalise_expr(*el.value)),
        size: el.size.map(|s| Box::new(normalise_expr(*s))),
        type_specs: el.type_specs,
        anno: Anno::default(),
    }
}

fn normalise_receive_after(ra: ReceiveAfter) -> ReceiveAfter {
    ReceiveAfter {
        timeout: Box::new(normalise_expr(*ra.timeout)),
        body: ra.body.into_iter().map(normalise_expr).collect(),
        anno: Anno::default(),
    }
}

fn normalise_qualifier(q: Qualifier) -> Qualifier {
    match q {
        Qualifier::Generate {
            strict,
            pattern,
            expr,
            ..
        } => Qualifier::Generate {
            strict,
            pattern: Box::new(normalise_expr(*pattern)),
            expr: Box::new(normalise_expr(*expr)),
            anno: Anno::default(),
        },
        Qualifier::BinGenerate {
            strict,
            pattern,
            expr,
            ..
        } => Qualifier::BinGenerate {
            strict,
            pattern: Box::new(normalise_expr(*pattern)),
            expr: Box::new(normalise_expr(*expr)),
            anno: Anno::default(),
        },
        Qualifier::MapGenerate {
            strict,
            key_pattern,
            value_pattern,
            expr,
            ..
        } => Qualifier::MapGenerate {
            strict,
            key_pattern: Box::new(normalise_expr(*key_pattern)),
            value_pattern: Box::new(normalise_expr(*value_pattern)),
            expr: Box::new(normalise_expr(*expr)),
            anno: Anno::default(),
        },
        Qualifier::Zip { qualifiers, .. } => Qualifier::Zip {
            qualifiers: qualifiers.into_iter().map(normalise_qualifier).collect(),
            anno: Anno::default(),
        },
        Qualifier::Filter { expr, .. } => Qualifier::Filter {
            expr: Box::new(normalise_expr(*expr)),
            anno: Anno::default(),
        },
    }
}

/// Normalise an expression: erase annos and canonicalise literals.
///
/// Literal canonicalisation: Cons chains of Integer codepoints terminated
/// by Nil are collapsed to Expr::String.  This handles non-ASCII strings
/// that the printer emits as `[C1, C2, ...]` which OTP recompiles to Cons
/// chains (see print.rs::print_string for the inverse direction).
fn normalise_expr(expr: Expr) -> Expr {
    match expr {
        Expr::Atom { value, .. } => Expr::Atom {
            value,
            anno: Anno::default(),
        },
        Expr::Integer { value, .. } => Expr::Integer {
            value,
            anno: Anno::default(),
        },
        Expr::BigInteger { value, .. } => Expr::BigInteger {
            value,
            anno: Anno::default(),
        },
        Expr::Float { value, .. } => Expr::Float {
            value,
            anno: Anno::default(),
        },
        // Collapse Char to Integer so that a round-tripped module compares
        // equal to the original. erl_pp emits `{char, _, C}` as bare integer
        // C; OTP re-parses that as `{integer, _, C}`. The by-design entry in
        // docs/stewardship/beam-compatibility.md ("Why does Char {value: 10} equate to Integer
        // {value: 10}?") documents that the equivalence relation must flatten
        // both to the same normalised form. Codepoints are non-negative u32
        // values that always fit i64 (max Unicode is 0x10FFFF << i64::MAX).
        Expr::Char { value, .. } => Expr::Integer {
            value: value as i64,
            anno: Anno::default(),
        },
        Expr::String { value, .. } => Expr::String {
            value,
            anno: Anno::default(),
        },
        Expr::Var { name, .. } => Expr::Var {
            name,
            anno: Anno::default(),
        },
        Expr::Match { pattern, expr, .. } => Expr::Match {
            pattern: Box::new(normalise_expr(*pattern)),
            expr: Box::new(normalise_expr(*expr)),
            anno: Anno::default(),
        },
        Expr::Nil { .. } => Expr::Nil {
            anno: Anno::default(),
        },
        Expr::Tuple { elements, .. } => Expr::Tuple {
            elements: elements.into_iter().map(normalise_expr).collect(),
            anno: Anno::default(),
        },
        Expr::Cons { head, tail, .. } => normalise_cons(*head, *tail),
        Expr::Map { entries, .. } => Expr::Map {
            entries: entries.into_iter().map(normalise_map_entry).collect(),
            anno: Anno::default(),
        },
        Expr::MapUpdate { base, entries, .. } => Expr::MapUpdate {
            base: Box::new(normalise_expr(*base)),
            entries: entries.into_iter().map(normalise_map_entry).collect(),
            anno: Anno::default(),
        },
        Expr::Bin { elements, .. } => Expr::Bin {
            elements: elements.into_iter().map(normalise_bin_element).collect(),
            anno: Anno::default(),
        },
        Expr::Record {
            base, name, fields, ..
        } => Expr::Record {
            base: base.map(|b| Box::new(normalise_expr(*b))),
            name,
            fields: fields
                .into_iter()
                .map(normalise_record_field_init)
                .collect(),
            anno: Anno::default(),
        },
        Expr::RecordFieldAccess {
            base, name, field, ..
        } => Expr::RecordFieldAccess {
            base: Box::new(normalise_expr(*base)),
            name,
            field,
            anno: Anno::default(),
        },
        Expr::RecordIndex { name, field, .. } => Expr::RecordIndex {
            name,
            field,
            anno: Anno::default(),
        },
        Expr::BinOp {
            op, left, right, ..
        } => Expr::BinOp {
            op,
            left: Box::new(normalise_expr(*left)),
            right: Box::new(normalise_expr(*right)),
            anno: Anno::default(),
        },
        Expr::UnaryOp { op, operand, .. } => Expr::UnaryOp {
            op,
            operand: Box::new(normalise_expr(*operand)),
            anno: Anno::default(),
        },
        Expr::Call { callee, args, .. } => Expr::Call {
            callee: Box::new(normalise_expr(*callee)),
            args: args.into_iter().map(normalise_expr).collect(),
            anno: Anno::default(),
        },
        Expr::Remote {
            module, function, ..
        } => Expr::Remote {
            module: Box::new(normalise_expr(*module)),
            function: Box::new(normalise_expr(*function)),
            anno: Anno::default(),
        },
        Expr::LocalFun {
            module,
            name,
            arity,
            ..
        } => Expr::LocalFun {
            module: module.map(|m| Box::new(normalise_expr(*m))),
            name: Box::new(normalise_expr(*name)),
            arity: Box::new(normalise_expr(*arity)),
            anno: Anno::default(),
        },
        Expr::LambdaFun { clauses, .. } => Expr::LambdaFun {
            clauses: clauses.into_iter().map(normalise_clause).collect(),
            anno: Anno::default(),
        },
        Expr::NamedFun { name, clauses, .. } => Expr::NamedFun {
            name,
            clauses: clauses.into_iter().map(normalise_clause).collect(),
            anno: Anno::default(),
        },
        Expr::Case {
            subject, clauses, ..
        } => Expr::Case {
            subject: Box::new(normalise_expr(*subject)),
            clauses: clauses.into_iter().map(normalise_clause).collect(),
            anno: Anno::default(),
        },
        Expr::If { clauses, .. } => Expr::If {
            clauses: clauses.into_iter().map(normalise_clause).collect(),
            anno: Anno::default(),
        },
        Expr::Receive {
            clauses,
            after_clause,
            ..
        } => Expr::Receive {
            clauses: clauses.into_iter().map(normalise_clause).collect(),
            after_clause: after_clause.map(normalise_receive_after),
            anno: Anno::default(),
        },
        Expr::Try {
            body,
            of_clauses,
            catch_clauses,
            after_body,
            ..
        } => Expr::Try {
            body: body.into_iter().map(normalise_expr).collect(),
            of_clauses: of_clauses.into_iter().map(normalise_clause).collect(),
            catch_clauses: catch_clauses.into_iter().map(normalise_clause).collect(),
            after_body: after_body.into_iter().map(normalise_expr).collect(),
            anno: Anno::default(),
        },
        Expr::Catch { expr, .. } => Expr::Catch {
            expr: Box::new(normalise_expr(*expr)),
            anno: Anno::default(),
        },
        Expr::Block { body, .. } => Expr::Block {
            body: body.into_iter().map(normalise_expr).collect(),
            anno: Anno::default(),
        },
        Expr::Maybe {
            body, else_clauses, ..
        } => Expr::Maybe {
            body: body.into_iter().map(normalise_expr).collect(),
            else_clauses: else_clauses.into_iter().map(normalise_clause).collect(),
            anno: Anno::default(),
        },
        Expr::MaybeMatch { pattern, expr, .. } => Expr::MaybeMatch {
            pattern: Box::new(normalise_expr(*pattern)),
            expr: Box::new(normalise_expr(*expr)),
            anno: Anno::default(),
        },
        Expr::Lc {
            elements,
            qualifiers,
            ..
        } => Expr::Lc {
            elements: elements.into_iter().map(normalise_expr).collect(),
            qualifiers: qualifiers.into_iter().map(normalise_qualifier).collect(),
            anno: Anno::default(),
        },
        Expr::Bc {
            element,
            qualifiers,
            ..
        } => Expr::Bc {
            element: Box::new(normalise_expr(*element)),
            qualifiers: qualifiers.into_iter().map(normalise_qualifier).collect(),
            anno: Anno::default(),
        },
        Expr::Mc {
            entries,
            qualifiers,
            ..
        } => Expr::Mc {
            entries: entries.into_iter().map(normalise_map_entry).collect(),
            qualifiers: qualifiers.into_iter().map(normalise_qualifier).collect(),
            anno: Anno::default(),
        },
    }
}

/// Normalise one owned Cons spine without rescanning each remaining tail.
fn normalise_cons(head: Expr, tail: Expr) -> Expr {
    let mut heads = vec![head];
    let mut current = tail;

    loop {
        match current {
            Expr::Cons { head, tail, .. } => {
                heads.push(*head);
                current = *tail;
            }
            tail => {
                let mut result = match tail {
                    Expr::Nil { .. } => {
                        let mut codepoints = Vec::new();
                        while let Some(codepoint) = heads.last().and_then(integer_expr_codepoint) {
                            heads.pop();
                            codepoints.push(codepoint);
                        }
                        codepoints.reverse();

                        if codepoints.is_empty() {
                            Expr::Nil {
                                anno: Anno::default(),
                            }
                        } else {
                            Expr::String {
                                value: codepoints,
                                anno: Anno::default(),
                            }
                        }
                    }
                    tail => normalise_expr(tail),
                };

                for head in heads.into_iter().rev() {
                    result = Expr::Cons {
                        head: Box::new(normalise_expr(head)),
                        tail: Box::new(result),
                        anno: Anno::default(),
                    };
                }
                return result;
            }
        }
    }
}

fn integer_expr_codepoint(expr: &Expr) -> Option<u32> {
    match expr {
        Expr::Integer { value, .. } if *value >= 0 && *value <= u32::MAX as i64 => {
            Some(*value as u32)
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::erl_ast::form::Module;
    use erly_symbols::Atom;

    fn make_module_with_function_body(expr: Expr) -> Module {
        let module_name: Atom = "m".parse().expect("atom");
        Module {
            name: module_name.clone(),
            forms: vec![
                Form::Module {
                    name: module_name,
                    anno: Anno::default(),
                },
                Form::Function {
                    name: "f".parse().expect("atom"),
                    arity: 0,
                    clauses: vec![Clause {
                        patterns: vec![],
                        guards: vec![],
                        body: vec![expr],
                        anno: Anno::default(),
                    }],
                    anno: Anno::default(),
                },
            ],
        }
    }

    fn extract_body_expr(module: Module) -> Expr {
        let form = module
            .forms
            .into_iter()
            .find(|f| matches!(f, Form::Function { .. }))
            .expect("function form");
        match form {
            Form::Function { mut clauses, .. } => clauses.remove(0).body.remove(0),
            _ => unreachable!(),
        }
    }

    fn cons(head: Expr, tail: Expr) -> Expr {
        Expr::Cons {
            head: Box::new(head),
            tail: Box::new(tail),
            anno: Anno::default(),
        }
    }

    fn integer(value: i64) -> Expr {
        Expr::Integer {
            value,
            anno: Anno::default(),
        }
    }

    #[test]
    fn mixed_cons_keeps_maximal_integer_string_suffix() {
        let expr = cons(
            Expr::Var {
                name: "Head".parse().expect("atom"),
                anno: Anno::default(),
            },
            cons(
                integer(65),
                cons(
                    integer(0x1f600),
                    Expr::Nil {
                        anno: Anno::default(),
                    },
                ),
            ),
        );

        let normalised = normalise_expr(expr);
        let Expr::Cons { head, tail, .. } = normalised else {
            panic!("mixed list must remain a cons");
        };
        assert!(matches!(*head, Expr::Var { .. }));
        assert_eq!(
            *tail,
            Expr::String {
                value: vec![65, 0x1f600],
                anno: Anno::default(),
            }
        );
    }

    #[test]
    fn long_improper_integer_cons_spine_normalises_without_tail_rescans() {
        const LEN: usize = 4_096;

        let mut expr = Expr::Var {
            name: "Tail".parse().expect("atom"),
            anno: Anno::default(),
        };
        for value in 0..LEN {
            expr = cons(integer(value as i64), expr);
        }

        let normalised = normalise_expr(expr);
        let mut current = &normalised;
        for expected in (0..LEN).rev() {
            let Expr::Cons { head, tail, .. } = current else {
                panic!("integer spine ended early");
            };
            assert!(matches!(
                head.as_ref(),
                Expr::Integer { value, .. } if *value == expected as i64
            ));
            current = tail;
        }
        assert!(matches!(current, Expr::Var { name, .. } if name.as_str() == "Tail"));
    }

    /// for_equivalence must collapse Expr::Char to Expr::Integer so that
    /// a round-tripped module (where erl_pp emits the char as a bare integer
    /// and OTP re-parses it as Expr::Integer) compares equal to the original.
    #[test]
    fn char_normalises_to_integer() {
        let char_mod = make_module_with_function_body(Expr::Char {
            value: 65,
            anno: Anno::default(),
        });
        let int_mod = make_module_with_function_body(Expr::Integer {
            value: 65,
            anno: Anno::default(),
        });

        let normed_char = extract_body_expr(for_equivalence(char_mod));
        let normed_int = extract_body_expr(for_equivalence(int_mod));
        assert_eq!(
            normed_char, normed_int,
            "Expr::Char{{65}} and Expr::Integer{{65}} must normalise to the same value"
        );
    }

    /// TypeExpr::Char must collapse to TypeExpr::Integer in the same way, for
    /// the same reason: erl_pp emits char literals in type positions as bare
    /// integers, so after re-parse they arrive as TypeExpr::Integer.
    #[test]
    fn type_char_normalises_to_integer() {
        use crate::erl_ast::form::TypeKind;
        use crate::erl_ast::type_expr::TypeExpr;

        let module_name: Atom = "m2".parse().expect("atom");
        let char_mod = Module {
            name: module_name.clone(),
            forms: vec![
                Form::Module {
                    name: module_name.clone(),
                    anno: Anno::default(),
                },
                Form::Type {
                    kind: TypeKind::Type,
                    name: "t".parse().expect("atom"),
                    params: vec![],
                    body: TypeExpr::Char {
                        value: 65,
                        anno: Anno::default(),
                    },
                    anno: Anno::default(),
                },
            ],
        };
        let int_mod = Module {
            name: module_name.clone(),
            forms: vec![
                Form::Module {
                    name: module_name,
                    anno: Anno::default(),
                },
                Form::Type {
                    kind: TypeKind::Type,
                    name: "t".parse().expect("atom"),
                    params: vec![],
                    body: TypeExpr::Integer {
                        value: 65,
                        anno: Anno::default(),
                    },
                    anno: Anno::default(),
                },
            ],
        };

        assert_eq!(
            for_equivalence(char_mod),
            for_equivalence(int_mod),
            "TypeExpr::Char{{65}} and TypeExpr::Integer{{65}} must normalise to the same value"
        );
    }
}
