//! Internal walker helpers.
//!
//! Provides `walk_expr_bottom_up` which rewrites an [`Expr`] tree by
//! first recursing into all sub-expressions and then applying the
//! caller-supplied closure to the result. Bottom-up order means nested
//! `andalso`/`orelse` are fully rewritten before the enclosing one
//! is visited, matching `sys_coverage.erl::expand/3`'s recursive shape.
//!
//! Guard positions are NOT visited by `walk_expr_bottom_up`: a separate
//! `walk_clause_body_only` entry-point descends into clause bodies only
//! and skips the `guards` field. Passes that must skip guards use this.
//!
//! Module-level entry point: `walk_module_bodies` applies the closure
//! to every `Expr` in every `Form::Function`'s clause bodies and
//! nested expression positions -- but NOT inside type forms or attribute
//! values (those do not contain `Expr` positions worth rewriting).

use rizer_erl_ast::{
    Clause, Expr, Form, MapEntry, Module, Qualifier, ReceiveAfter, RecordFieldInit,
};

use crate::error::RewriteError;

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Walk every `Expr` in every `Form::Function` in `module`, applying `f`
/// bottom-up to body positions only. Guard sequences are skipped.
///
/// Per OTP's `sys_coverage.erl::expand/3`: desugaring guard boolean-ops
/// into body `case` expressions would change observable behaviour, so
/// passes that rewrite expressions need a guards-skipping walker. v0.1
/// has no consumer for a "walk guards too" variant; one earns its
/// place if a pass surfaces the need.
pub fn walk_module_bodies_no_guards(
    module: Module,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
) -> Result<Module, RewriteError> {
    let forms = module
        .forms
        .into_iter()
        .map(|form| walk_form(form, f, true))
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
    skip_guards: bool,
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
                .map(|c| walk_clause(c, f, skip_guards))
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

pub fn walk_clause(
    clause: Clause,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
    skip_guards: bool,
) -> Result<Clause, RewriteError> {
    // Walk patterns (pattern positions accept the same grammar as exprs
    // in OTP's absform; our Expr enum covers both).
    let patterns = clause
        .patterns
        .into_iter()
        .map(|e| walk_expr_bottom_up(e, f))
        .collect::<Result<Vec<_>, _>>()?;

    // Walk guard sequences unless the caller requests we skip them.
    let guards = if skip_guards {
        clause.guards
    } else {
        clause
            .guards
            .into_iter()
            .map(|seq| {
                seq.into_iter()
                    .map(|e| walk_expr_bottom_up(e, f))
                    .collect::<Result<Vec<_>, _>>()
            })
            .collect::<Result<Vec<_>, _>>()?
    };

    let body = clause
        .body
        .into_iter()
        .map(|e| walk_expr_bottom_up(e, f))
        .collect::<Result<Vec<_>, _>>()?;

    Ok(Clause {
        patterns,
        guards,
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
            // Lambda clauses: walk body and patterns, skip guards per
            // the same skip_guards=false logic (we pass false here since
            // the caller controls guard-skipping at the module level, not
            // within arbitrary lambdas). Lambdas inside body positions have
            // their own closure scope; guard-skip propagates from the module
            // walker, not from here. We always fully walk lambda clauses.
            clauses: walk_clauses_full(clauses, f)?,
            anno,
        },
        Expr::NamedFun {
            name,
            clauses,
            anno,
        } => Expr::NamedFun {
            name,
            clauses: walk_clauses_full(clauses, f)?,
            anno,
        },

        // Control flow.
        Expr::Case {
            subject,
            clauses,
            anno,
        } => Expr::Case {
            subject: Box::new(walk_expr_bottom_up(*subject, f)?),
            clauses: walk_clauses_full(clauses, f)?,
            anno,
        },
        Expr::If { clauses, anno } => Expr::If {
            clauses: walk_clauses_full(clauses, f)?,
            anno,
        },
        Expr::Receive {
            clauses,
            after_clause,
            anno,
        } => Expr::Receive {
            clauses: walk_clauses_full(clauses, f)?,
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
            of_clauses: walk_clauses_full(of_clauses, f)?,
            catch_clauses: walk_clauses_full(catch_clauses, f)?,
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
            else_clauses: walk_clauses_full(else_clauses, f)?,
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
/// (lambdas, case arms, etc.) where the guard-skip decision has already been
/// applied at the outer body level.
fn walk_clauses_full(
    clauses: Vec<Clause>,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
) -> Result<Vec<Clause>, RewriteError> {
    clauses
        .into_iter()
        .map(|c| walk_clause(c, f, false))
        .collect()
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
        // Filter: walk the sub-expression. Note: DesugarBooleanOps skips
        // andalso/orelse inside Filter qualifiers for correctness (guard-test
        // context; desugaring would change silent failure to raised exception).
        // The walk itself still recurses into the filter expression; the
        // skip is handled in the closure supplied by DesugarBooleanOps, not here.
        Qualifier::Filter { expr, anno } => Ok(Qualifier::Filter {
            expr: Box::new(walk_expr_bottom_up(*expr, f)?),
            anno,
        }),
    }
}
