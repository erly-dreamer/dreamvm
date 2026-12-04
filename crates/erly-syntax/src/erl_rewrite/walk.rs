//! Internal walker helpers.
//!
//! Two filter policies cross the same recursion, selected by [`FilterMode`]:
//!
//! - [`walk_expr_bottom_up`] is the exhaustive workhorse ([`FilterMode::Descend`]):
//!   it recurses into all sub-expressions (including comprehension filter
//!   qualifier expressions) and then applies the closure to the result.
//!   Bottom-up order means nested `andalso`/`orelse` (or nested branch nodes)
//!   are fully rewritten before the enclosing one is visited. This mirrors OTP
//!   `sys_coverage.erl` munge_qs, which munges filter expressions via munge_expr
//!   (full recursion).
//!
//! - Module-level entry point [`walk_module_bodies_no_guards`]
//!   ([`FilterMode::SkipGuardTests`]) applies a caller-supplied closure to every
//!   `Expr` in every `Form::Function`'s clause patterns and bodies, but leaves
//!   guard contexts intact: rewriting there would turn a silent guard failure
//!   into a raised exception, changing observable semantics. Clause guard
//!   sequences (`Clause.guards`) are always passed through. Comprehension
//!   filter qualifier expressions are passed through only when they ARE guard
//!   tests (`crate::erl_rewrite::guard::is_guard_test`, mirroring `erl_lint:is_guard_test/1`);
//!   non-guard-test filters (calls, record ops, `f(X) andalso g(X)`) ARE
//!   descended into. This matches OTP `sys_coverage.erl::expand_qualifiers`,
//!   which skips only filters for which `erl_lint:is_guard_test/1` returns
//!   true.

use crate::erl_ast::{
    Clause, Expr, Form, MapEntry, Module, Qualifier, ReceiveAfter, RecordFieldDecl, RecordFieldInit,
};

use crate::erl_rewrite::error::RewriteError;
use crate::erl_rewrite::guard::is_guard_test;

/// How the walker treats comprehension `Qualifier::Filter` expressions.
///
/// Generator qualifier source expressions are always descended into in both
/// modes (a generator is not a guard test); the two modes differ only on the
/// filter qualifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FilterMode {
    /// Descend into every filter expression unconditionally. Used by the
    /// exhaustive bottom-up walk (e.g. `EveryBranch` instrumentation), matching
    /// OTP munge_qs.
    Descend,
    /// Descend into a filter expression only when it is NOT a guard test;
    /// pass guard-test filters through unchanged. Used by the boolean-op
    /// desugaring walk, matching OTP `expand_qualifiers`.
    SkipGuardTests,
    /// Like [`FilterMode::Descend`], and additionally visit clause guard
    /// sequences. Used by read-only scans that must see guard calls.
    IncludeGuards,
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Walk every `Expr` in every `Form::Function` in `module`, applying `f`
/// bottom-up to body and pattern positions ([`FilterMode::SkipGuardTests`]).
/// Clause guard sequences (`Clause.guards`) are always left alone. Comprehension
/// filter qualifier expressions are left alone only when they ARE guard tests;
/// non-guard-test filters are descended into.
///
/// Per OTP's `sys_coverage.erl::expand_qualifiers`: expanding
/// `andalso`/`orelse` in a guard-test position would change observable
/// behaviour (silent guard-failure becomes a raised exception), so guard tests
/// are skipped; non-guard-test filters are ordinary body expressions and are
/// expanded.
pub fn walk_module_bodies_no_guards(
    module: Module,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
) -> Result<Module, RewriteError> {
    let forms = module
        .forms
        .into_iter()
        .map(|form| walk_form(form, f, FilterMode::SkipGuardTests, false))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Module {
        name: module.name,
        forms,
    })
}

/// Walk every `Expr` in `module` like [`walk_module_bodies_no_guards`], but
/// also visit clause guard sequences and guard-test comprehension filters.
/// For read-only scans: a pass that rewrites through this walker would change
/// guard semantics.
pub(crate) fn walk_module_exprs_and_guards(
    module: Module,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
) -> Result<Module, RewriteError> {
    let forms = module
        .forms
        .into_iter()
        .map(|form| walk_form(form, f, FilterMode::IncludeGuards, true))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Module {
        name: module.name,
        forms,
    })
}

/// Walk every body/pattern `Expr` in every `Form::Function` plus field default
/// expressions in `Form::Record` and `Form::NativeRecord` while skipping guard
/// contexts (`FilterMode::SkipGuardTests`).
pub(crate) fn walk_module_bodies_and_record_defaults(
    module: Module,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
) -> Result<Module, RewriteError> {
    let forms = module
        .forms
        .into_iter()
        .map(|form| walk_form(form, f, FilterMode::SkipGuardTests, true))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Module {
        name: module.name,
        forms,
    })
}

/// Walk the expression positions in one form plus field default
/// expressions in `Form::Record` / `Form::NativeRecord`, skipping guard
/// contexts ([`FilterMode::SkipGuardTests`]).
///
/// This lets passes combine their form-level transformation with the body
/// walk in one module-form collection. Record defaults are visited because
/// they are expressions evaluated wherever the record is built, so
/// reference rewrites must reach them too.
pub(crate) fn walk_form_bodies_and_record_defaults(
    form: Form,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
) -> Result<Form, RewriteError> {
    walk_form(form, f, FilterMode::SkipGuardTests, true)
}

// ---------------------------------------------------------------------------
// Form-level walker
// ---------------------------------------------------------------------------

fn walk_form(
    form: Form,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
    mode: FilterMode,
    include_record_defaults: bool,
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
                .map(|c| walk_clause(c, f, mode))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Form::Function {
                name,
                arity,
                clauses,
                anno,
            })
        }
        // Record field defaults are expressions evaluated wherever the record
        // is built, so scans and reference rewrites (like `RenameFunction`)
        // visit them when `include_record_defaults` is true.
        Form::Record { name, fields, anno } if include_record_defaults => Ok(Form::Record {
            name,
            fields: walk_record_defaults(fields, f, mode)?,
            anno,
        }),
        Form::NativeRecord { name, fields, anno } if include_record_defaults => {
            Ok(Form::NativeRecord {
                name,
                fields: walk_record_defaults(fields, f, mode)?,
                anno,
            })
        }
        // All other form kinds carry no Expr positions worth rewriting.
        other => Ok(other),
    }
}

fn walk_record_defaults(
    fields: Vec<RecordFieldDecl>,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
    mode: FilterMode,
) -> Result<Vec<RecordFieldDecl>, RewriteError> {
    fields
        .into_iter()
        .map(|mut field| {
            if let Some(default) = field.default.take() {
                field.default = Some(RecordFieldInit {
                    value: walk_expr(default.value, f, mode)?,
                    ..default
                });
            }
            Ok(field)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Clause-level walker
// ---------------------------------------------------------------------------

fn walk_clause(
    clause: Clause,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
    mode: FilterMode,
) -> Result<Clause, RewriteError> {
    // Walk patterns (pattern positions accept the same grammar as exprs
    // in OTP's absform; our Expr enum covers both). Guard sequences are
    // left intact unless the mode asks to visit them -- they sit in a guard context that bans the call shape
    // a body-position rewrite would emit, and desugaring there would
    // change silent failure into a raised exception.
    let patterns = clause
        .patterns
        .into_iter()
        .map(|e| walk_expr(e, f, mode))
        .collect::<Result<Vec<_>, _>>()?;

    let body = clause
        .body
        .into_iter()
        .map(|e| walk_expr(e, f, mode))
        .collect::<Result<Vec<_>, _>>()?;

    let guards = if mode == FilterMode::IncludeGuards {
        clause
            .guards
            .into_iter()
            .map(|alternative| {
                alternative
                    .into_iter()
                    .map(|e| walk_expr(e, f, mode))
                    .collect::<Result<Vec<_>, _>>()
            })
            .collect::<Result<Vec<_>, _>>()?
    } else {
        clause.guards
    };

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
/// first, then the node itself), descending into every sub-expression
/// including comprehension filter qualifiers. The full `Expr` enum is covered;
/// adding a variant to `Expr` that carries sub-expressions must be reflected in
/// [`walk_expr`] or the compiler will warn about non-exhaustive patterns.
pub fn walk_expr_bottom_up(
    expr: Expr,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
) -> Result<Expr, RewriteError> {
    walk_expr(expr, f, FilterMode::Descend)
}

/// Recursion core shared by both filter policies; see [`FilterMode`].
fn walk_expr(
    expr: Expr,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
    mode: FilterMode,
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
            pattern: Box::new(walk_expr(*pattern, f, mode)?),
            expr: Box::new(walk_expr(*rhs, f, mode)?),
            anno,
        },

        // Construction.
        Expr::Tuple { elements, anno } => Expr::Tuple {
            elements: walk_exprs(elements, f, mode)?,
            anno,
        },
        // A list walks its tails in a loop, so its length costs no stack.
        // The order matches recursion: heads first to last, then the final
        // tail, then `f` on each inner cell from the last to the first (the
        // outermost cell reaches `f` below like any other node).
        Expr::Cons { head, tail, anno } => {
            let head = walk_expr(*head, f, mode)?;
            let mut inner = Vec::new();
            let mut rest = *tail;
            while let Expr::Cons { head, tail, anno } = rest {
                inner.push((walk_expr(*head, f, mode)?, anno));
                rest = *tail;
            }
            let mut tail = walk_expr(rest, f, mode)?;
            for (head, anno) in inner.into_iter().rev() {
                tail = f(Expr::Cons {
                    head: Box::new(head),
                    tail: Box::new(tail),
                    anno,
                })?;
            }
            Expr::Cons {
                head: Box::new(head),
                tail: Box::new(tail),
                anno,
            }
        }
        Expr::Map { entries, anno } => Expr::Map {
            entries: walk_map_entries(entries, f, mode)?,
            anno,
        },
        Expr::MapUpdate {
            base,
            entries,
            anno,
        } => Expr::MapUpdate {
            base: Box::new(walk_expr(*base, f, mode)?),
            entries: walk_map_entries(entries, f, mode)?,
            anno,
        },
        Expr::Bin { elements, anno } => {
            let elements = elements
                .into_iter()
                .map(|el| {
                    Ok(crate::erl_ast::BinElement {
                        value: Box::new(walk_expr(*el.value, f, mode)?),
                        size: el
                            .size
                            .map(|s| walk_expr(*s, f, mode).map(Box::new))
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
                .map(|b| walk_expr(*b, f, mode).map(Box::new))
                .transpose()?;
            let fields = fields
                .into_iter()
                .map(|fi| {
                    Ok(RecordFieldInit {
                        name: fi.name,
                        value: walk_expr(fi.value, f, mode)?,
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
            base: Box::new(walk_expr(*base, f, mode)?),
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
            left: Box::new(walk_expr(*left, f, mode)?),
            right: Box::new(walk_expr(*right, f, mode)?),
            anno,
        },
        Expr::UnaryOp { op, operand, anno } => Expr::UnaryOp {
            op,
            operand: Box::new(walk_expr(*operand, f, mode)?),
            anno,
        },

        // Calls.
        Expr::Call { callee, args, anno } => Expr::Call {
            callee: Box::new(walk_expr(*callee, f, mode)?),
            args: walk_exprs(args, f, mode)?,
            anno,
        },
        Expr::Remote {
            module,
            function,
            anno,
        } => Expr::Remote {
            module: Box::new(walk_expr(*module, f, mode)?),
            function: Box::new(walk_expr(*function, f, mode)?),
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
                .map(|m| walk_expr(*m, f, mode).map(Box::new))
                .transpose()?,
            name: Box::new(walk_expr(*name, f, mode)?),
            arity: Box::new(walk_expr(*arity, f, mode)?),
            anno,
        },
        Expr::LambdaFun { clauses, anno } => Expr::LambdaFun {
            clauses: walk_clauses(clauses, f, mode)?,
            anno,
        },
        Expr::NamedFun {
            name,
            clauses,
            anno,
        } => Expr::NamedFun {
            name,
            clauses: walk_clauses(clauses, f, mode)?,
            anno,
        },

        // Control flow.
        Expr::Case {
            subject,
            clauses,
            anno,
        } => Expr::Case {
            subject: Box::new(walk_expr(*subject, f, mode)?),
            clauses: walk_clauses(clauses, f, mode)?,
            anno,
        },
        Expr::If { clauses, anno } => Expr::If {
            clauses: walk_clauses(clauses, f, mode)?,
            anno,
        },
        Expr::Receive {
            clauses,
            after_clause,
            anno,
        } => Expr::Receive {
            clauses: walk_clauses(clauses, f, mode)?,
            after_clause: after_clause
                .map(|a| {
                    Ok(ReceiveAfter {
                        timeout: Box::new(walk_expr(*a.timeout, f, mode)?),
                        body: walk_exprs(a.body, f, mode)?,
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
            body: walk_exprs(body, f, mode)?,
            of_clauses: walk_clauses(of_clauses, f, mode)?,
            catch_clauses: walk_clauses(catch_clauses, f, mode)?,
            after_body: walk_exprs(after_body, f, mode)?,
            anno,
        },
        Expr::Catch { expr: inner, anno } => Expr::Catch {
            expr: Box::new(walk_expr(*inner, f, mode)?),
            anno,
        },
        Expr::Block { body, anno } => Expr::Block {
            body: walk_exprs(body, f, mode)?,
            anno,
        },
        Expr::Maybe {
            body,
            else_clauses,
            anno,
        } => Expr::Maybe {
            body: walk_exprs(body, f, mode)?,
            else_clauses: walk_clauses(else_clauses, f, mode)?,
            anno,
        },
        Expr::MaybeMatch {
            pattern,
            expr: rhs,
            anno,
        } => Expr::MaybeMatch {
            pattern: Box::new(walk_expr(*pattern, f, mode)?),
            expr: Box::new(walk_expr(*rhs, f, mode)?),
            anno,
        },

        // Comprehensions.
        Expr::Lc {
            elements,
            qualifiers,
            anno,
        } => Expr::Lc {
            elements: walk_exprs(elements, f, mode)?,
            qualifiers: walk_qualifiers(qualifiers, f, mode)?,
            anno,
        },
        Expr::Bc {
            element,
            qualifiers,
            anno,
        } => Expr::Bc {
            element: Box::new(walk_expr(*element, f, mode)?),
            qualifiers: walk_qualifiers(qualifiers, f, mode)?,
            anno,
        },
        Expr::Mc {
            entries,
            qualifiers,
            anno,
        } => Expr::Mc {
            entries: walk_map_entries(entries, f, mode)?,
            qualifiers: walk_qualifiers(qualifiers, f, mode)?,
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
    mode: FilterMode,
) -> Result<Vec<Expr>, RewriteError> {
    exprs.into_iter().map(|e| walk_expr(e, f, mode)).collect()
}

fn walk_map_entries(
    entries: Vec<MapEntry>,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
    mode: FilterMode,
) -> Result<Vec<MapEntry>, RewriteError> {
    entries
        .into_iter()
        .map(|e| {
            Ok(MapEntry {
                kind: e.kind,
                key: walk_expr(e.key, f, mode)?,
                value: walk_expr(e.value, f, mode)?,
                anno: e.anno,
            })
        })
        .collect()
}

/// Walk every clause; guards are left intact except in [`FilterMode::IncludeGuards`].
fn walk_clauses(
    clauses: Vec<Clause>,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
    mode: FilterMode,
) -> Result<Vec<Clause>, RewriteError> {
    clauses
        .into_iter()
        .map(|c| walk_clause(c, f, mode))
        .collect()
}

fn walk_qualifiers(
    qualifiers: Vec<Qualifier>,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
    mode: FilterMode,
) -> Result<Vec<Qualifier>, RewriteError> {
    qualifiers
        .into_iter()
        .map(|q| walk_qualifier(q, f, mode))
        .collect()
}

fn walk_qualifier(
    q: Qualifier,
    f: &mut dyn FnMut(Expr) -> Result<Expr, RewriteError>,
    mode: FilterMode,
) -> Result<Qualifier, RewriteError> {
    match q {
        Qualifier::Generate {
            strict,
            pattern,
            expr,
            anno,
        } => Ok(Qualifier::Generate {
            strict,
            pattern: Box::new(walk_expr(*pattern, f, mode)?),
            expr: Box::new(walk_expr(*expr, f, mode)?),
            anno,
        }),
        Qualifier::BinGenerate {
            strict,
            pattern,
            expr,
            anno,
        } => Ok(Qualifier::BinGenerate {
            strict,
            pattern: Box::new(walk_expr(*pattern, f, mode)?),
            expr: Box::new(walk_expr(*expr, f, mode)?),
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
            key_pattern: Box::new(walk_expr(*key_pattern, f, mode)?),
            value_pattern: Box::new(walk_expr(*value_pattern, f, mode)?),
            expr: Box::new(walk_expr(*expr, f, mode)?),
            anno,
        }),
        Qualifier::Zip { qualifiers, anno } => Ok(Qualifier::Zip {
            qualifiers: walk_qualifiers(qualifiers, f, mode)?,
            anno,
        }),
        Qualifier::Filter { expr, anno } => {
            let expr = match mode {
                // Exhaustive walk: descend into the filter expression, matching
                // OTP munge_qs (filter munged via munge_expr).
                FilterMode::Descend | FilterMode::IncludeGuards => {
                    Box::new(walk_expr(*expr, f, mode)?)
                }
                // Boolean-op desugaring: a filter that IS a guard test stays a
                // guard test -- desugaring `andalso`/`orelse` there would turn a
                // silent guard failure (element excluded from the comprehension)
                // into a raised exception, changing observable semantics. A
                // filter that is NOT a guard test is an ordinary body expression
                // and is descended into. Per OTP `expand_qualifiers` (lines
                // 166-187), which skips only filters where
                // `erl_lint:is_guard_test/1` returns true.
                FilterMode::SkipGuardTests => {
                    if is_guard_test(&expr) {
                        expr
                    } else {
                        Box::new(walk_expr(*expr, f, mode)?)
                    }
                }
            };
            Ok(Qualifier::Filter { expr, anno })
        }
    }
}
