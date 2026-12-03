//! `Uninstrument` pass: removes counter-bump calls inserted by `Instrument`.
//!
//! Identification is structural: any `Call` whose callee is the remote
//! `bump_call_module:bump_call_function` is removed. If a user's original
//! source legitimately called the configured `M:F`, those calls are removed
//! too; callers that care should choose a bump-call name unlikely to
//! collide.
//!
//! Round-trip guarantee: `Uninstrument::run(Instrument::run(m))` == `m` for
//! any module that contained no calls to the configured `M:F` before
//! instrumentation, with one documented exception. On the normal path
//! `Instrument` always prepends to a non-empty body, so removing bumps
//! yields the original non-empty body. The exception: Instrument wraps a
//! comprehension head in a line-0 single-expression block, and the inverse
//! unwraps that shape, so a user-authored comprehension head that is itself
//! a single-expression block annotated at line 0 is indistinguishable from
//! the wrapper and is unwrapped too. That covers scanner-produced modules
//! as well: `erl_scan:string/2` with a start line of 0 annotates a
//! `begin x end` head at line 0, so the guarantee's exception applies to
//! every line-zero single-expression block head, however it was
//! produced.
//!
//! Collision handling: if every expression in some clause body is a call to
//! the configured bump `M:F` (the user's source genuinely calls the same
//! M:F we are stripping), the pass refuses with
//! `RewriteError::BumpCallCollision` rather than silently synthesising an
//! `Expr::Atom("ok")` placeholder. The synthetic-`ok` shape would produce a
//! `Module` whose semantics diverge from the original: the user wrote
//! `Mod:fun(), Mod:fun()` expecting two calls, we would hand back `ok`,
//! and the user has no signal that the assumed-unique bump `M:F` actually
//! collided. Surfacing as a typed error lets the caller pick a different
//! bump `M:F` and retry.

use crate::erl_ast::{Clause, Expr, Form, Module};
use erly_symbols::{Atom, FunctionRef, ModuleRef};

use crate::erl_rewrite::error::RewriteError;
use crate::erl_rewrite::pass::Pass;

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
        clause_anno: &crate::erl_ast::Anno,
    ) -> Result<Vec<Expr>, RewriteError> {
        let kept = body
            .into_iter()
            .filter(|expr| !self.is_bump_call(expr))
            .map(|expr| self.uninstrument_expr(expr, func))
            .collect::<Result<Vec<_>, _>>()?;

        if kept.is_empty() {
            return Err(RewriteError::BumpCallCollision {
                function: Box::new(func.clone()),
                anno: clause_anno.clone(),
            });
        }

        Ok(kept)
    }

    fn uninstrument_expr(&self, expr: Expr, func: &FunctionRef) -> Result<Expr, RewriteError> {
        match expr {
            Expr::Case {
                subject,
                clauses,
                anno,
            } => Ok(Expr::Case {
                // The subject is an expression position the forward walkers
                // descend into: `case (case X of ..) of ..` nests a branch
                // node there and its bumps must be stripped too.
                subject: Box::new(self.uninstrument_expr(*subject, func)?),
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
                        Ok::<crate::erl_ast::ReceiveAfter, RewriteError>(
                            crate::erl_ast::ReceiveAfter {
                                timeout: Box::new(self.uninstrument_expr(*ra.timeout, func)?),
                                body: self.remove_bumps(ra.body, func, &ra.anno)?,
                                anno: ra.anno,
                            },
                        )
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
                        Ok(crate::erl_ast::MapEntry {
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
            // Expression-valued children: the forward walkers
            // (`walk_expr_bottom_up`, `instrument_expr_every_line`) descend
            // into every position an expression can occupy, so a branch node
            // nested in a match RHS, tuple, list, map, bitstring, record,
            // operand, or call argument is instrumented and must be mirrored
            // here or leftover bumps survive the round trip.
            Expr::Match {
                pattern,
                expr,
                anno,
            } => Ok(Expr::Match {
                pattern,
                expr: Box::new(self.uninstrument_expr(*expr, func)?),
                anno,
            }),
            Expr::Tuple { elements, anno } => Ok(Expr::Tuple {
                elements: elements
                    .into_iter()
                    .map(|e| self.uninstrument_expr(e, func))
                    .collect::<Result<Vec<_>, _>>()?,
                anno,
            }),
            Expr::Cons { head, tail, anno } => Ok(Expr::Cons {
                head: Box::new(self.uninstrument_expr(*head, func)?),
                tail: Box::new(self.uninstrument_expr(*tail, func)?),
                anno,
            }),
            Expr::Map { entries, anno } => Ok(Expr::Map {
                entries: self.uninstrument_map_entries(entries, func)?,
                anno,
            }),
            Expr::MapUpdate {
                base,
                entries,
                anno,
            } => Ok(Expr::MapUpdate {
                base: Box::new(self.uninstrument_expr(*base, func)?),
                entries: self.uninstrument_map_entries(entries, func)?,
                anno,
            }),
            Expr::Bin { elements, anno } => Ok(Expr::Bin {
                elements: elements
                    .into_iter()
                    .map(|mut el| {
                        el.value = Box::new(self.uninstrument_expr(*el.value, func)?);
                        if let Some(size) = el.size.take() {
                            el.size = Some(Box::new(self.uninstrument_expr(*size, func)?));
                        }
                        Ok(el)
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                anno,
            }),
            Expr::Record {
                base,
                name,
                fields,
                anno,
            } => Ok(Expr::Record {
                base: base
                    .map(|b| self.uninstrument_expr(*b, func))
                    .transpose()?
                    .map(Box::new),
                name,
                fields: fields
                    .into_iter()
                    .map(|mut fi| {
                        fi.value = self.uninstrument_expr(fi.value, func)?;
                        Ok(fi)
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                anno,
            }),
            Expr::RecordFieldAccess {
                base,
                name,
                field,
                anno,
            } => Ok(Expr::RecordFieldAccess {
                base: Box::new(self.uninstrument_expr(*base, func)?),
                name,
                field,
                anno,
            }),
            Expr::Call { callee, args, anno } => Ok(Expr::Call {
                callee: Box::new(self.uninstrument_expr(*callee, func)?),
                args: args
                    .into_iter()
                    .map(|a| self.uninstrument_expr(a, func))
                    .collect::<Result<Vec<_>, _>>()?,
                anno,
            }),
            Expr::Remote {
                module,
                function,
                anno,
            } => Ok(Expr::Remote {
                module: Box::new(self.uninstrument_expr(*module, func)?),
                function: Box::new(self.uninstrument_expr(*function, func)?),
                anno,
            }),
            Expr::LocalFun {
                module,
                name,
                arity,
                anno,
            } => Ok(Expr::LocalFun {
                module: module
                    .map(|m| self.uninstrument_expr(*m, func))
                    .transpose()?
                    .map(Box::new),
                name: Box::new(self.uninstrument_expr(*name, func)?),
                arity: Box::new(self.uninstrument_expr(*arity, func)?),
                anno,
            }),
            Expr::UnaryOp { op, operand, anno } => Ok(Expr::UnaryOp {
                op,
                operand: Box::new(self.uninstrument_expr(*operand, func)?),
                anno,
            }),
            Expr::BinOp {
                op,
                left,
                right,
                anno,
            } => Ok(Expr::BinOp {
                op,
                left: Box::new(self.uninstrument_expr(*left, func)?),
                right: Box::new(self.uninstrument_expr(*right, func)?),
                anno,
            }),
            Expr::Catch { expr, anno } => Ok(Expr::Catch {
                expr: Box::new(self.uninstrument_expr(*expr, func)?),
                anno,
            }),
            // Pass through all other variants unchanged.
            other => Ok(other),
        }
    }

    fn uninstrument_map_entries(
        &self,
        entries: Vec<crate::erl_ast::MapEntry>,
        func: &FunctionRef,
    ) -> Result<Vec<crate::erl_ast::MapEntry>, RewriteError> {
        entries
            .into_iter()
            .map(|mut e| {
                e.key = self.uninstrument_expr(e.key, func)?;
                e.value = self.uninstrument_expr(e.value, func)?;
                Ok(e)
            })
            .collect()
    }

    fn uninstrument_qualifiers(
        &self,
        qualifiers: Vec<crate::erl_ast::Qualifier>,
        func: &FunctionRef,
    ) -> Result<Vec<crate::erl_ast::Qualifier>, RewriteError> {
        qualifiers
            .into_iter()
            .map(|q| self.uninstrument_qualifier(q, func))
            .collect()
    }

    fn uninstrument_qualifier(
        &self,
        q: crate::erl_ast::Qualifier,
        func: &FunctionRef,
    ) -> Result<crate::erl_ast::Qualifier, RewriteError> {
        use crate::erl_ast::Qualifier;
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
    /// A line-0 single-expression block is our wrapper's exact shape, and the
    /// two are structurally indistinguishable, so such a head is always
    /// unwrapped, including a user-authored block the source scanner
    /// annotated at line 0. Genuine blocks carrying a real source line are
    /// left as blocks (with bumps stripped), preserving the round trip; see
    /// the module-level guarantee for the narrowed exception this implies.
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
