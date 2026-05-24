//! Internal walker helpers.
//!
//! Module-level entry point [`walk_module_bodies_no_guards`] applies a
//! caller-supplied closure to every `Expr` in every `Form::Function`'s
//! clause patterns and bodies. Guard contexts are intentionally left
//! intact at every clause depth -- rewriting there would turn a silent
//! guard failure into a raised exception, changing observable semantics.
//! Specifically: clause guard sequences (`Clause.guards`) and comprehension
//! filter qualifier expressions (`Qualifier::Filter`) are both guard-test
//! contexts and are passed through unchanged. This matches the OTP
//! `sys_coverage.erl::expand/3` precedent (lines 122-187).
//!
//! [`walk_expr_bottom_up`] is the workhorse: it recurses into all
//! sub-expressions and then applies the closure to the result.
//! Bottom-up order means nested `andalso`/`orelse` are fully rewritten
//! before the enclosing one is visited.

use rizer_erl_ast::{
    Clause, Expr, Form, MapEntry, Module, Qualifier, ReceiveAfter, RecordFieldInit,
};

use crate::error::RewriteError;

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Walk every `Expr` in every `Form::Function` in `module`, applying `f`
/// bottom-up to body and pattern positions. Guard contexts are left alone:
/// clause guard sequences (`Clause.guards`) and comprehension filter
/// qualifier expressions (`Qualifier::Filter`) are passed through unchanged.
///
/// Per OTP's `sys_coverage.erl::expand/3` (lines 122-187): desugaring
/// guard boolean-ops into body `case` expressions would change observable
/// behaviour (silent guard-failure becomes a raised exception). v0.1 has no
/// consumer for a "walk guards too" variant; one earns its place if a
/// pass surfaces the need.
pub fn walk_module_bodies_no_guards(
    module: Module,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
) -> Result<Module, RewriteError> {
    let forms = module
        .forms
        .into_iter()
        .map(|form| walk_form(form, f))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Module {
        name: module.name,
        forms,
    })
}

// ---------------------------------------------------------------------------
// Form-level walker
// ---------------------------------------------------------------------------

fn walk_form(
    form: Form,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
) -> Result<Form, RewriteError> {
    match form {
        Form::Function {
            name,
            arity,
            clauses,
            anno,
        } => {
            let clauses = clauses
                .into_iter()
                .map(|c| walk_clause(c, f))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Form::Function {
                name,
                arity,
                clauses,
                anno,
            })
        }
        // All other form kinds carry no Expr positions worth rewriting.
        other => Ok(other),
    }
}

// ---------------------------------------------------------------------------
// Clause-level walker
// ---------------------------------------------------------------------------

fn walk_clause(
    clause: Clause,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
) -> Result<Clause, RewriteError> {
    // Walk patterns (pattern positions accept the same grammar as exprs
    // in OTP's absform; our Expr enum covers both). Guard sequences are
    // left intact -- they sit in a guard context that bans the call shape
    // a body-position rewrite would emit, and desugaring there would
    // change silent failure into a raised exception.
    let patterns = clause
        .patterns
        .into_iter()
        .map(|e| walk_expr_bottom_up(e, f))
        .collect::<Result<Vec<_>, _>>()?;

    let body = clause
        .body
        .into_iter()
        .map(|e| walk_expr_bottom_up(e, f))
        .collect::<Result<Vec<_>, _>>()?;

    Ok(Clause {
        patterns,
        guards: clause.guards,
        body,
        anno: clause.anno,
    })
}

// ---------------------------------------------------------------------------
// Expression-level bottom-up walker
// ---------------------------------------------------------------------------

/// Walk `expr` recursively, applying `f` to each node bottom-up (children
/// first, then the node itself). The full `Expr` enum is covered; adding a
/// variant to `Expr` that carries sub-expressions must be reflected here or
/// the compiler will warn about non-exhaustive patterns.
pub fn walk_expr_bottom_up(
    expr: Expr,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
) -> Result<Expr, RewriteError> {
    let rewritten = match expr {
        // Leaves: no sub-expressions.
        Expr::Atom { .. }
        | Expr::Integer { .. }
        | Expr::BigInteger { .. }
        | Expr::Float { .. }
        | Expr::Char { .. }
        | Expr::String { .. }
        | Expr::Var { .. }
        | Expr::Nil { .. }
        | Expr::RecordIndex { .. } => expr,

        // Match: rewrite both pattern and expr sides.
        Expr::Match {
            pattern,
            expr: rhs,
            anno,
        } => Expr::Match {
            pattern: Box::new(walk_expr_bottom_up(*pattern, f)?),
            expr: Box::new(walk_expr_bottom_up(*rhs, f)?),
            anno,
        },

        // Construction.
        Expr::Tuple { elements, anno } => Expr::Tuple {
            elements: walk_exprs(elements, f)?,
            anno,
        },
        Expr::Cons { head, tail, anno } => Expr::Cons {
            head: Box::new(walk_expr_bottom_up(*head, f)?),
            tail: Box::new(walk_expr_bottom_up(*tail, f)?),
            anno,
        },
        Expr::Map { entries, anno } => Expr::Map {
            entries: walk_map_entries(entries, f)?,
            anno,
        },
        Expr::MapUpdate {
            base,
            entries,
            anno,
        } => Expr::MapUpdate {
            base: Box::new(walk_expr_bottom_up(*base, f)?),
            entries: walk_map_entries(entries, f)?,
            anno,
        },
        Expr::Bin { elements, anno } => {
            let elements = elements
                .into_iter()
                .map(|el| {
                    Ok(rizer_erl_ast::BinElement {
                        value: Box::new(walk_expr_bottom_up(*el.value, f)?),
                        size: el
                            .size
                            .map(|s| walk_expr_bottom_up(*s, f).map(Box::new))
                            .transpose()?,
                        type_specs: el.type_specs,
                        anno: el.anno,
                    })
                })
                .collect::<Result<Vec<_>, RewriteError>>()?;
            Expr::Bin { elements, anno }
        }

        // Records.
        Expr::Record {
            base,
            name,
            fields,
            anno,
        } => {
            let base = base
                .map(|b| walk_expr_bottom_up(*b, f).map(Box::new))
                .transpose()?;
            let fields = fields
                .into_iter()
                .map(|fi| {
                    Ok(RecordFieldInit {
                        name: fi.name,
                        value: walk_expr_bottom_up(fi.value, f)?,
                        anno: fi.anno,
                    })
                })
                .collect::<Result<Vec<_>, RewriteError>>()?;
            Expr::Record {
                base,
                name,
                fields,
                anno,
            }
        }
        Expr::RecordFieldAccess {
            base,
            name,
            field,
            anno,
        } => Expr::RecordFieldAccess {
            base: Box::new(walk_expr_bottom_up(*base, f)?),
            name,
            field,
            anno,
        },

        // Operators.
        Expr::BinOp {
            op,
            left,
            right,
            anno,
        } => Expr::BinOp {
            op,
            left: Box::new(walk_expr_bottom_up(*left, f)?),
            right: Box::new(walk_expr_bottom_up(*right, f)?),
            anno,
        },
        Expr::UnaryOp { op, operand, anno } => Expr::UnaryOp {
            op,
            operand: Box::new(walk_expr_bottom_up(*operand, f)?),
            anno,
        },

        // Calls.
        Expr::Call { callee, args, anno } => Expr::Call {
            callee: Box::new(walk_expr_bottom_up(*callee, f)?),
            args: walk_exprs(args, f)?,
            anno,
        },
        Expr::Remote {
            module,
            function,
            anno,
        } => Expr::Remote {
            module: Box::new(walk_expr_bottom_up(*module, f)?),
            function: Box::new(walk_expr_bottom_up(*function, f)?),
            anno,
        },

        // Funs.
        Expr::LocalFun {
            module,
            name,
            arity,
            anno,
        } => Expr::LocalFun {
            module: module
                .map(|m| walk_expr_bottom_up(*m, f).map(Box::new))
                .transpose()?,
            name: Box::new(walk_expr_bottom_up(*name, f)?),
            arity: Box::new(walk_expr_bottom_up(*arity, f)?),
            anno,
        },
        Expr::LambdaFun { clauses, anno } => Expr::LambdaFun {
            clauses: walk_clauses(clauses, f)?,
            anno,
        },
        Expr::NamedFun {
            name,
            clauses,
            anno,
        } => Expr::NamedFun {
            name,
            clauses: walk_clauses(clauses, f)?,
            anno,
        },

        // Control flow.
        Expr::Case {
            subject,
            clauses,
            anno,
        } => Expr::Case {
            subject: Box::new(walk_expr_bottom_up(*subject, f)?),
            clauses: walk_clauses(clauses, f)?,
            anno,
        },
        Expr::If { clauses, anno } => Expr::If {
            clauses: walk_clauses(clauses, f)?,
            anno,
        },
        Expr::Receive {
            clauses,
            after_clause,
            anno,
        } => Expr::Receive {
            clauses: walk_clauses(clauses, f)?,
            after_clause: after_clause
                .map(|a| {
                    Ok(ReceiveAfter {
                        timeout: Box::new(walk_expr_bottom_up(*a.timeout, f)?),
                        body: walk_exprs(a.body, f)?,
                        anno: a.anno,
                    })
                })
                .transpose()?,
            anno,
        },
        Expr::Try {
            body,
            of_clauses,
            catch_clauses,
            after_body,
            anno,
        } => Expr::Try {
            body: walk_exprs(body, f)?,
            of_clauses: walk_clauses(of_clauses, f)?,
            catch_clauses: walk_clauses(catch_clauses, f)?,
            after_body: walk_exprs(after_body, f)?,
            anno,
        },
        Expr::Catch { expr: inner, anno } => Expr::Catch {
            expr: Box::new(walk_expr_bottom_up(*inner, f)?),
            anno,
        },
        Expr::Block { body, anno } => Expr::Block {
            body: walk_exprs(body, f)?,
            anno,
        },
        Expr::Maybe {
            body,
            else_clauses,
            anno,
        } => Expr::Maybe {
            body: walk_exprs(body, f)?,
            else_clauses: walk_clauses(else_clauses, f)?,
            anno,
        },
        Expr::MaybeMatch {
            pattern,
            expr: rhs,
            anno,
        } => Expr::MaybeMatch {
            pattern: Box::new(walk_expr_bottom_up(*pattern, f)?),
            expr: Box::new(walk_expr_bottom_up(*rhs, f)?),
            anno,
        },

        // Comprehensions.
        Expr::Lc {
            elements,
            qualifiers,
            anno,
        } => Expr::Lc {
            elements: walk_exprs(elements, f)?,
            qualifiers: walk_qualifiers(qualifiers, f)?,
            anno,
        },
        Expr::Bc {
            element,
            qualifiers,
            anno,
        } => Expr::Bc {
            element: Box::new(walk_expr_bottom_up(*element, f)?),
            qualifiers: walk_qualifiers(qualifiers, f)?,
            anno,
        },
        Expr::Mc {
            entries,
            qualifiers,
            anno,
        } => Expr::Mc {
            entries: walk_map_entries(entries, f)?,
            qualifiers: walk_qualifiers(qualifiers, f)?,
            anno,
        },
    };

    // Apply the caller's closure to the fully-rewritten node.
    f(rewritten)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn walk_exprs(
    exprs: Vec<Expr>,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
) -> Result<Vec<Expr>, RewriteError> {
    exprs
        .into_iter()
        .map(|e| walk_expr_bottom_up(e, f))
        .collect()
}

fn walk_map_entries(
    entries: Vec<MapEntry>,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
) -> Result<Vec<MapEntry>, RewriteError> {
    entries
        .into_iter()
        .map(|e| {
            Ok(MapEntry {
                kind: e.kind,
                key: walk_expr_bottom_up(e.key, f)?,
                value: walk_expr_bottom_up(e.value, f)?,
                anno: e.anno,
            })
        })
        .collect()
}

/// Walk clauses without any guard-skip. Used for sub-expression positions
/// Walk every clause; each clause's guards are left intact.
fn walk_clauses(
    clauses: Vec<Clause>,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
) -> Result<Vec<Clause>, RewriteError> {
    clauses.into_iter().map(|c| walk_clause(c, f)).collect()
}

fn walk_qualifiers(
    qualifiers: Vec<Qualifier>,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
) -> Result<Vec<Qualifier>, RewriteError> {
    qualifiers
        .into_iter()
        .map(|q| walk_qualifier(q, f))
        .collect()
}

fn walk_qualifier(
    q: Qualifier,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
) -> Result<Qualifier, RewriteError> {
    match q {
        Qualifier::Generate {
            strict,
            pattern,
            expr,
            anno,
        } => Ok(Qualifier::Generate {
            strict,
            pattern: Box::new(walk_expr_bottom_up(*pattern, f)?),
            expr: Box::new(walk_expr_bottom_up(*expr, f)?),
            anno,
        }),
        Qualifier::BinGenerate {
            strict,
            pattern,
            expr,
            anno,
        } => Ok(Qualifier::BinGenerate {
            strict,
            pattern: Box::new(walk_expr_bottom_up(*pattern, f)?),
            expr: Box::new(walk_expr_bottom_up(*expr, f)?),
            anno,
        }),
        Qualifier::MapGenerate {
            strict,
            key_pattern,
            value_pattern,
            expr,
            anno,
        } => Ok(Qualifier::MapGenerate {
            strict,
            key_pattern: Box::new(walk_expr_bottom_up(*key_pattern, f)?),
            value_pattern: Box::new(walk_expr_bottom_up(*value_pattern, f)?),
            expr: Box::new(walk_expr_bottom_up(*expr, f)?),
            anno,
        }),
        Qualifier::Zip { qualifiers, anno } => Ok(Qualifier::Zip {
            qualifiers: walk_qualifiers(qualifiers, f)?,
            anno,
        }),
        // Filter: the filter expression is a guard-test context -- desugaring
        // boolean ops here would turn a silent guard failure (element excluded
        // from the comprehension) into a raised case_clause exception, changing
        // observable semantics. Consistent with how clause guard sequences are
        // handled, the filter expression is left intact and the closure is not
        // applied. Per OTP sys_coverage.erl:122-187.
        Qualifier::Filter { expr, anno } => Ok(Qualifier::Filter { expr, anno }),
    }
}
