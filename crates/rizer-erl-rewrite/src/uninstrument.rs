//! `Uninstrument` pass: removes counter-bump calls inserted by `Instrument`.
//!
//! Identification is structural: any `Call` whose callee is the remote
//! `bump_call_module:bump_call_function` is removed. If an original source
//! called the configured `M:F` legitimately, those calls are removed too --
//! consumers that care should choose a bump-call name unlikely to collide.
//!
//! Round-trip guarantee: `Uninstrument::run(Instrument::run(m))` == `m` for
//! any module that contained no calls to the configured `M:F` before
//! instrumentation.
//!
//! Edge case: if every expression in a clause body was a bump call, the body
//! becomes empty after removal. An empty body is a compile error in Erlang,
//! so the pass leaves a single `Expr::Atom("ok")` synthetic literal in place.
//!
//! When does this happen? Uninstrument matches structurally -- it removes
//! every call whose callee is the configured `M:F`, whether inserted by
//! `Instrument` or authored by the user. A user whose original Erlang source
//! legitimately calls the configured bump `M:F` can produce an all-bump body
//! after stripping. The round-trip guarantee holds for modules that had no
//! calls to the configured `M:F` before instrumentation; on that path
//! `Instrument` always prepends to a non-empty body, so the empty-body branch
//! is never reached. Outside the round-trip path (e.g. standalone invocation
//! or a bump `M:F` that collides with user code) the guard prevents producing
//! a `Module` with an empty body that Erlang would reject as a syntax error.

use rizer_erl_ast::{Anno, Clause, Expr, Form, Module};
use rizer_symbols::Atom;

use crate::error::RewriteError;
use crate::pass::Pass;

/// Removes bump calls inserted by `Instrument`.
///
/// Matches by callee atoms: any `remote_module:remote_function(...)` call
/// whose module and function atoms match is removed from clause bodies.
pub struct Uninstrument {
    /// Module atom of the bump callee to remove.
    pub bump_call_module: Atom,
    /// Function atom of the bump callee to remove.
    pub bump_call_function: Atom,
}

impl Pass for Uninstrument {
    fn name(&self) -> &'static str {
        "Uninstrument"
    }

    fn run(&self, module: Module) -> Result<Module, RewriteError> {
        let forms = module
            .forms
            .into_iter()
            .map(|form| match form {
                Form::Function {
                    name,
                    arity,
                    clauses,
                    anno,
                } => {
                    let clauses = clauses
                        .into_iter()
                        .map(|clause| self.uninstrument_clause(clause))
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(Form::Function {
                        name,
                        arity,
                        clauses,
                        anno,
                    })
                }
                other => Ok(other),
            })
            .collect::<Result<Vec<_>, RewriteError>>()?;
        Ok(Module {
            name: module.name,
            forms,
        })
    }
}

impl Uninstrument {
    fn uninstrument_clause(&self, clause: Clause) -> Result<Clause, RewriteError> {
        let body = self.remove_bumps(clause.body);
        Ok(Clause {
            patterns: clause.patterns,
            guards: clause.guards,
            body,
            anno: clause.anno,
        })
    }

    fn remove_bumps(&self, body: Vec<Expr>) -> Vec<Expr> {
        let mut result: Vec<Expr> = body
            .into_iter()
            .filter(|e| !self.is_bump_call(e))
            // Descend into sub-expressions that may contain branch bodies.
            .map(|e| self.uninstrument_expr(e))
            .collect();

        if result.is_empty() {
            // Empty body is a compile error in Erlang; leave a synthetic `ok`.
            result.push(Expr::Atom {
                value: "ok".parse().expect("static atom"),
                anno: Anno::new(0).with_generated(true),
            });
        }
        result
    }

    fn uninstrument_expr(&self, expr: Expr) -> Expr {
        match expr {
            Expr::Case {
                subject,
                clauses,
                anno,
            } => Expr::Case {
                subject,
                clauses: clauses
                    .into_iter()
                    .map(|c| {
                        let body = self.remove_bumps(c.body);
                        Clause { body, ..c }
                    })
                    .collect(),
                anno,
            },
            Expr::If { clauses, anno } => Expr::If {
                clauses: clauses
                    .into_iter()
                    .map(|c| {
                        let body = self.remove_bumps(c.body);
                        Clause { body, ..c }
                    })
                    .collect(),
                anno,
            },
            Expr::Receive {
                clauses,
                after_clause,
                anno,
            } => Expr::Receive {
                clauses: clauses
                    .into_iter()
                    .map(|c| {
                        let body = self.remove_bumps(c.body);
                        Clause { body, ..c }
                    })
                    .collect(),
                after_clause,
                anno,
            },
            Expr::Try {
                body,
                of_clauses,
                catch_clauses,
                after_body,
                anno,
            } => Expr::Try {
                body: self.remove_bumps(body),
                of_clauses: of_clauses
                    .into_iter()
                    .map(|c| {
                        let body = self.remove_bumps(c.body);
                        Clause { body, ..c }
                    })
                    .collect(),
                catch_clauses: catch_clauses
                    .into_iter()
                    .map(|c| {
                        let body = self.remove_bumps(c.body);
                        Clause { body, ..c }
                    })
                    .collect(),
                after_body: self.remove_bumps(after_body),
                anno,
            },
            Expr::LambdaFun { clauses, anno } => Expr::LambdaFun {
                clauses: clauses
                    .into_iter()
                    .map(|c| {
                        let body = self.remove_bumps(c.body);
                        Clause { body, ..c }
                    })
                    .collect(),
                anno,
            },
            Expr::NamedFun {
                name,
                clauses,
                anno,
            } => Expr::NamedFun {
                name,
                clauses: clauses
                    .into_iter()
                    .map(|c| {
                        let body = self.remove_bumps(c.body);
                        Clause { body, ..c }
                    })
                    .collect(),
                anno,
            },
            Expr::Block { body, anno } => Expr::Block {
                body: self.remove_bumps(body),
                anno,
            },
            // Pass through all other variants unchanged.
            other => other,
        }
    }

    /// Returns `true` if `expr` is a remote call matching
    /// `bump_call_module:bump_call_function(...)`.
    fn is_bump_call(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Call { callee, .. } => match callee.as_ref() {
                Expr::Remote {
                    module, function, ..
                } => {
                    matches_atom(module, &self.bump_call_module)
                        && matches_atom(function, &self.bump_call_function)
                }
                _ => false,
            },
            _ => false,
        }
    }
}

fn matches_atom(expr: &Expr, expected: &Atom) -> bool {
    match expr {
        Expr::Atom { value, .. } => value == expected,
        _ => false,
    }
}
