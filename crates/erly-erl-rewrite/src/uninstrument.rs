//! `Uninstrument` pass: removes counter-bump calls inserted by `Instrument`.
//!
//! Identification is structural: any `Call` whose callee is the remote
//! `bump_call_module:bump_call_function` is removed. If a user's original
//! source legitimately called the configured `M:F`, those calls are removed
//! too -- consumers that care should choose a bump-call name unlikely to
//! collide.
//!
//! Round-trip guarantee: `Uninstrument::run(Instrument::run(m))` == `m` for
//! any module that contained no calls to the configured `M:F` before
//! instrumentation. On that path `Instrument` always prepends to a non-empty
//! body, so removing bumps yields the original non-empty body.
//!
//! Collision handling: if every expression in some clause body is a call to
//! the configured bump `M:F` (the user's source genuinely calls the same
//! M:F we are stripping), the pass refuses with
//! `RewriteError::BumpCallCollision` rather than silently synthesising an
//! `Expr::Atom("ok")` placeholder. The synthetic-`ok` shape would produce a
//! `Module` whose semantics diverge from the original -- the user wrote
//! `Mod:fun(), Mod:fun()` expecting two calls, we would hand back `ok` --
//! and the user has no signal that the assumed-unique bump `M:F` actually
//! collided. Surfacing as a typed error lets the consumer pick a different
//! bump `M:F` and retry.

use erly_erl_ast::{Clause, Expr, Form, Module};
use erly_symbols::{Atom, FunctionRef, ModuleRef};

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
        let module_ref = ModuleRef::from_atom(&module.name);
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
                    let arity_u8: u8 =
                        u32::try_into(arity).map_err(|_| RewriteError::InvariantViolation {
                            pass: "Uninstrument",
                            reason: format!(
                                "function {name}/{arity} has arity > 255 \
                                 (OTP bound is 255 per erlang:fun_info/2)"
                            ),
                        })?;
                    let func_ref = FunctionRef::new(module_ref.clone(), name.clone(), arity_u8);
                    let clauses = clauses
                        .into_iter()
                        .map(|clause| self.uninstrument_clause(clause, &func_ref))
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
    fn uninstrument_clause(
        &self,
        clause: Clause,
        func: &FunctionRef,
    ) -> Result<Clause, RewriteError> {
        let body = self.remove_bumps(clause.body, func, &clause.anno)?;
        Ok(Clause {
            patterns: clause.patterns,
            guards: clause.guards,
            body,
            anno: clause.anno,
        })
    }

    fn remove_bumps(
        &self,
        body: Vec<Expr>,
        func: &FunctionRef,
        clause_anno: &erly_erl_ast::Anno,
    ) -> Result<Vec<Expr>, RewriteError> {
        // Pass 1: filter out the bump-call expressions at this body level.
        let kept: Vec<Expr> = body.into_iter().filter(|e| !self.is_bump_call(e)).collect();

        if kept.is_empty() {
            return Err(RewriteError::BumpCallCollision {
                function: Box::new(func.clone()),
                anno: clause_anno.clone(),
            });
        }

        // Pass 2: descend into surviving sub-expressions that may carry
        // their own clause bodies. Any inner collision propagates up.
        kept.into_iter()
            .map(|e| self.uninstrument_expr(e, func))
            .collect()
    }

    fn uninstrument_expr(&self, expr: Expr, func: &FunctionRef) -> Result<Expr, RewriteError> {
        match expr {
            Expr::Case {
                subject,
                clauses,
                anno,
            } => Ok(Expr::Case {
                subject,
                clauses: self.uninstrument_clauses(clauses, func)?,
                anno,
            }),
            Expr::If { clauses, anno } => Ok(Expr::If {
                clauses: self.uninstrument_clauses(clauses, func)?,
                anno,
            }),
            Expr::Receive {
                clauses,
                after_clause,
                anno,
            } => {
                // Instrument descends into the `after T -> Body` body (EveryLine
                // via `instrument_body_every_line`, EveryBranch via the bottom-up
                // walker). Uninstrument must mirror that descent or leftover bumps
                // remain in the after body and the round-trip contract breaks. The
                // timeout expression and clauses also carry body-bearing sub-nodes,
                // which `uninstrument_expr` / `uninstrument_clauses` strip.
                let after_clause = after_clause
                    .map(|ra| {
                        Ok::<erly_erl_ast::ReceiveAfter, RewriteError>(erly_erl_ast::ReceiveAfter {
                            timeout: Box::new(self.uninstrument_expr(*ra.timeout, func)?),
                            body: self.remove_bumps(ra.body, func, &ra.anno)?,
                            anno: ra.anno,
                        })
                    })
                    .transpose()?;
                Ok(Expr::Receive {
                    clauses: self.uninstrument_clauses(clauses, func)?,
                    after_clause,
                    anno,
                })
            }
            Expr::Try {
                body,
                of_clauses,
                catch_clauses,
                after_body,
                anno,
            } => {
                // `body` and `after_body` belong to the enclosing function
                // clause's source position, so we attribute them at `anno`.
                let body = self.remove_bumps(body, func, &anno)?;
                let of_clauses = self.uninstrument_clauses(of_clauses, func)?;
                let catch_clauses = self.uninstrument_clauses(catch_clauses, func)?;
                let after_body = if after_body.is_empty() {
                    after_body
                } else {
                    self.remove_bumps(after_body, func, &anno)?
                };
                Ok(Expr::Try {
                    body,
                    of_clauses,
                    catch_clauses,
                    after_body,
                    anno,
                })
            }
            Expr::LambdaFun { clauses, anno } => Ok(Expr::LambdaFun {
                clauses: self.uninstrument_clauses(clauses, func)?,
                anno,
            }),
            Expr::NamedFun {
                name,
                clauses,
                anno,
            } => Ok(Expr::NamedFun {
                name,
                clauses: self.uninstrument_clauses(clauses, func)?,
                anno,
            }),
            Expr::Block { body, anno } => Ok(Expr::Block {
                body: self.remove_bumps(body, func, &anno)?,
                anno,
            }),
            // `maybe Body [else ElseClauses] end` -- instrument descends into
            // both the maybe body and each else-clause body (EveryLine treats
            // them as independent statement sequences).  Uninstrument must
            // mirror that descent or the round-trip contract breaks.
            Expr::Maybe {
                body,
                else_clauses,
                anno,
            } => {
                let body = self.remove_bumps(body, func, &anno)?;
                let else_clauses = self.uninstrument_clauses(else_clauses, func)?;
                Ok(Expr::Maybe {
                    body,
                    else_clauses,
                    anno,
                })
            }
            // `Pattern ?= Expression` inside a maybe block: recurse into
            // the RHS expression (which may itself contain body-bearing nodes).
            Expr::MaybeMatch {
                pattern,
                expr,
                anno,
            } => Ok(Expr::MaybeMatch {
                pattern,
                expr: Box::new(self.uninstrument_expr(*expr, func)?),
                anno,
            }),
            // Comprehensions: Instrument descends into the head element(s) and
            // into each qualifier's source / filter expression (EveryLine via
            // `instrument_expr_every_line`, EveryBranch via the bottom-up walk).
            // A bump lands inside a comprehension when a qualifier or head
            // expression carries a nested body-bearing construct (a `begin`
            // block, a `case`, ...). Uninstrument must mirror that descent or
            // the round-trip contract breaks (see the matching `instrument.rs`
            // Lc/Bc/Mc arms and OTP `sys_coverage.erl` munge_qualifiers).
            Expr::Lc {
                elements,
                qualifiers,
                anno,
            } => {
                let elements = elements
                    .into_iter()
                    .map(|e| self.uninstrument_comprehension_head(e, func))
                    .collect::<Result<Vec<_>, RewriteError>>()?;
                Ok(Expr::Lc {
                    elements,
                    qualifiers: self.uninstrument_qualifiers(qualifiers, func)?,
                    anno,
                })
            }
            Expr::Bc {
                element,
                qualifiers,
                anno,
            } => Ok(Expr::Bc {
                element: Box::new(self.uninstrument_comprehension_head(*element, func)?),
                qualifiers: self.uninstrument_qualifiers(qualifiers, func)?,
                anno,
            }),
            Expr::Mc {
                entries,
                qualifiers,
                anno,
            } => {
                let entries = entries
                    .into_iter()
                    .map(|e| {
                        Ok(erly_erl_ast::MapEntry {
                            kind: e.kind,
                            key: self.uninstrument_comprehension_head(e.key, func)?,
                            value: self.uninstrument_comprehension_head(e.value, func)?,
                            anno: e.anno,
                        })
                    })
                    .collect::<Result<Vec<_>, RewriteError>>()?;
                Ok(Expr::Mc {
                    entries,
                    qualifiers: self.uninstrument_qualifiers(qualifiers, func)?,
                    anno,
                })
            }
            // Pass through all other variants unchanged.
            other => Ok(other),
        }
    }

    fn uninstrument_qualifiers(
        &self,
        qualifiers: Vec<erly_erl_ast::Qualifier>,
        func: &FunctionRef,
    ) -> Result<Vec<erly_erl_ast::Qualifier>, RewriteError> {
        qualifiers
            .into_iter()
            .map(|q| self.uninstrument_qualifier(q, func))
            .collect()
    }

    fn uninstrument_qualifier(
        &self,
        q: erly_erl_ast::Qualifier,
        func: &FunctionRef,
    ) -> Result<erly_erl_ast::Qualifier, RewriteError> {
        use erly_erl_ast::Qualifier;
        match q {
            Qualifier::Generate {
                strict,
                pattern,
                expr,
                anno,
            } => Ok(Qualifier::Generate {
                strict,
                pattern,
                expr: Box::new(self.uninstrument_expr(*expr, func)?),
                anno,
            }),
            Qualifier::BinGenerate {
                strict,
                pattern,
                expr,
                anno,
            } => Ok(Qualifier::BinGenerate {
                strict,
                pattern,
                expr: Box::new(self.uninstrument_expr(*expr, func)?),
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
                key_pattern,
                value_pattern,
                expr: Box::new(self.uninstrument_expr(*expr, func)?),
                anno,
            }),
            Qualifier::Zip { qualifiers, anno } => Ok(Qualifier::Zip {
                qualifiers: self.uninstrument_qualifiers(qualifiers, func)?,
                anno,
            }),
            Qualifier::Filter { expr, anno } => Ok(Qualifier::Filter {
                expr: Box::new(self.uninstrument_expr(*expr, func)?),
                anno,
            }),
        }
    }

    /// Invert [`instrument_comprehension_head`]: Instrument wraps a
    /// comprehension head in a `?BLOCK1` block (line 0 for a non-block head)
    /// so the head's line gets a bump. Strip the bumps and unwrap our synthetic
    /// wrapper back to the bare head expression.
    ///
    /// A user-authored `begin ... end` head carries a real source line, so we
    /// only unwrap the line-0 single-expr block that Instrument introduces; a
    /// genuine block is left as a block (with bumps stripped) to preserve the
    /// round-trip in both directions.
    fn uninstrument_comprehension_head(
        &self,
        head: Expr,
        func: &FunctionRef,
    ) -> Result<Expr, RewriteError> {
        match head {
            Expr::Block { body, anno } => {
                let body = self.remove_bumps(body, func, &anno)?;
                // Our `?BLOCK1` wrapper for a non-block head is a line-0,
                // single-expression block. Unwrap exactly that shape.
                if anno.line == 0 && body.len() == 1 {
                    Ok(body.into_iter().next().expect("len checked == 1"))
                } else {
                    Ok(Expr::Block { body, anno })
                }
            }
            // Head was already a non-block expression that Instrument wrapped;
            // but if for some reason it is not a block here, recurse normally.
            other => self.uninstrument_expr(other, func),
        }
    }

    fn uninstrument_clauses(
        &self,
        clauses: Vec<Clause>,
        func: &FunctionRef,
    ) -> Result<Vec<Clause>, RewriteError> {
        clauses
            .into_iter()
            .map(|c| self.uninstrument_clause(c, func))
            .collect()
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
