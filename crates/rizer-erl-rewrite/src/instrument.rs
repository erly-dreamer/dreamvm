//! `Instrument` pass: inserts counter-bump calls at selected sites.
//!
//! Inserts a `Call` expression at the start of each selected clause body.
//! Guard positions are skipped -- arbitrary `M:F` calls are not legal in
//! guards (per `erl_internal:guard_bif/2`). See scope doc for details.

use std::sync::Arc;

use rizer_erl_ast::{Anno, Clause, Expr, Form, Module};
use rizer_symbols::{Atom, FunctionRef, ModuleRef};

use crate::error::RewriteError;
use crate::pass::Pass;

/// Describes the call to emit at each instrumentation site.
pub struct BumpCall {
    /// Module atom for the bump callee (e.g. `counters`).
    pub module: Atom,
    /// Function atom for the bump callee (e.g. `add`).
    pub function: Atom,
    /// How to build the argument list.
    pub args_template: BumpArgsTemplate,
}

/// How to compute the argument list for a bump call.
pub enum BumpArgsTemplate {
    /// Modern OTP cover shape: `counters:add(Cref, Index, 1)`.
    ///
    /// Emits `counters:add(Cref, <per_site_index>, 1)` where `Cref` is
    /// a variable the caller is expected to have in scope.
    CounterAdd,
    /// Caller-supplied arg-list builder. Use this when the counter
    /// mechanism is anything other than `counters` (e.g. `ets:update_counter`,
    /// `erlang:put`, a custom sink).
    ///
    /// `Arc<dyn Fn>` so `Instrument` stays `Send + Sync + Clone`.
    Custom(CustomBumpArgs),
}

/// Caller-supplied arg-list builder fired by [`BumpArgsTemplate::Custom`].
///
/// The `Arc` keeps [`BumpArgsTemplate`] (and therefore [`Instrument`])
/// `Send + Sync + Clone` while leaving closure state to the caller.
pub type CustomBumpArgs = Arc<dyn Fn(&InstrumentContext) -> Vec<Expr> + Send + Sync>;

impl Clone for BumpArgsTemplate {
    fn clone(&self) -> Self {
        match self {
            BumpArgsTemplate::CounterAdd => BumpArgsTemplate::CounterAdd,
            BumpArgsTemplate::Custom(f) => BumpArgsTemplate::Custom(Arc::clone(f)),
        }
    }
}

/// Context supplied to a `BumpArgsTemplate::Custom` closure.
pub struct InstrumentContext {
    /// Module atom.
    pub module: Atom,
    /// Function atom.
    pub function: Atom,
    /// Function arity.
    pub arity: u32,
    /// Zero-based clause index within the function.
    pub clause_index: u32,
    /// Source line of the clause.
    pub line: u32,
    /// Global zero-based per-site index across the whole module (in emission
    /// order). Populated before the closure is invoked so custom counter sinks
    /// (e.g. `counters:add(persistent_term:get({cover, M}), Index+1, 1)`) can
    /// encode the site's position without maintaining their own counter.
    pub index: u32,
}

/// Which sites in the module to instrument.
pub enum InstrumentSite {
    /// Instrument every function-clause body.
    EveryClauseBody,
    /// Instrument every branch arm (`case` / `if` clause body).
    EveryBranch,
    /// Instrument only functions matching the listed refs.
    Functions {
        /// Function references to instrument.
        refs: Vec<FunctionRef>,
    },
    /// Instrument specific clauses by `(function_ref, clause_index)`.
    SpecificClauses {
        /// `(FunctionRef, clause_index)` pairs.
        entries: Vec<(FunctionRef, u32)>,
    },
}

/// Inserts counter-bump calls at chosen sites in the AST.
pub struct Instrument {
    /// The bump call to emit.
    pub bump_call: BumpCall,
    /// Which sites to instrument.
    pub sites: Vec<InstrumentSite>,
}

impl Pass for Instrument {
    fn name(&self) -> &'static str {
        "Instrument"
    }

    fn run(&self, module: Module) -> Result<Module, RewriteError> {
        let module_ref = ModuleRef::from_atom(&module.name);
        let module_atom = module.name.clone();
        let mut site_counter: u32 = 0;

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
                            pass: "Instrument",
                            reason: format!(
                                "function {name}/{arity} has arity > 255 \
                                 (OTP bound is 255 per erlang:fun_info/2)"
                            ),
                        })?;
                    let func_ref = FunctionRef::new(module_ref.clone(), name.clone(), arity_u8);

                    let clauses = clauses
                        .into_iter()
                        .enumerate()
                        .map(|(clause_idx, clause)| {
                            let ctx = InstrumentContext {
                                module: module_atom.clone(),
                                function: name.clone(),
                                arity,
                                clause_index: clause_idx as u32,
                                line: clause.anno.line,
                                // `index` is set inside `make_bump_call_expr`
                                // right before the Custom closure fires.
                                index: 0,
                            };
                            if self.should_instrument_clause(
                                &func_ref,
                                clause_idx as u32,
                                &module_atom,
                                arity,
                            )? {
                                let bump = self.make_bump_call(&ctx, &mut site_counter);
                                let mut body = vec![bump];
                                body.extend(instrument_exprs_if_every_branch(
                                    clause.body,
                                    &self.bump_call,
                                    &module_atom,
                                    &name,
                                    arity,
                                    clause_idx as u32,
                                    clause.anno.line,
                                    &mut site_counter,
                                    self.is_every_branch(),
                                )?);
                                Ok(Clause {
                                    patterns: clause.patterns,
                                    guards: clause.guards,
                                    body,
                                    anno: clause.anno,
                                })
                            } else if self.is_every_branch() {
                                // Not instrumenting the clause head, but still
                                // descend for sub-branches.
                                let body = instrument_exprs_if_every_branch(
                                    clause.body,
                                    &self.bump_call,
                                    &module_atom,
                                    &name,
                                    arity,
                                    clause_idx as u32,
                                    clause.anno.line,
                                    &mut site_counter,
                                    true,
                                )?;
                                Ok(Clause {
                                    patterns: clause.patterns,
                                    guards: clause.guards,
                                    body,
                                    anno: clause.anno,
                                })
                            } else {
                                Ok(clause)
                            }
                        })
                        .collect::<Result<Vec<_>, RewriteError>>()?;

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

impl Instrument {
    fn is_every_branch(&self) -> bool {
        self.sites
            .iter()
            .any(|s| matches!(s, InstrumentSite::EveryBranch))
    }

    fn should_instrument_clause(
        &self,
        func_ref: &FunctionRef,
        clause_idx: u32,
        _module: &Atom,
        _arity: u32,
    ) -> Result<bool, RewriteError> {
        for site in &self.sites {
            match site {
                InstrumentSite::EveryClauseBody => return Ok(true),
                InstrumentSite::EveryBranch => return Ok(true),
                InstrumentSite::Functions { refs } => {
                    if refs.contains(func_ref) {
                        return Ok(true);
                    }
                }
                InstrumentSite::SpecificClauses { entries } => {
                    for (fr, idx) in entries {
                        if fr == func_ref && *idx == clause_idx {
                            return Ok(true);
                        }
                    }
                }
            }
        }
        Ok(false)
    }

    fn make_bump_call(&self, ctx: &InstrumentContext, site_counter: &mut u32) -> Expr {
        let index = *site_counter;
        *site_counter += 1;
        let a = Anno::new(ctx.line);
        make_bump_call_expr(&self.bump_call, ctx, index, a)
    }
}

fn make_bump_call_expr(bump: &BumpCall, ctx: &InstrumentContext, index: u32, anno: Anno) -> Expr {
    let args = match &bump.args_template {
        BumpArgsTemplate::CounterAdd => {
            vec![
                Expr::Var {
                    name: "Cref".parse().expect("static atom"),
                    anno: anno.clone(),
                },
                Expr::Integer {
                    value: index as i64,
                    anno: anno.clone(),
                },
                Expr::Integer {
                    value: 1,
                    anno: anno.clone(),
                },
            ]
        }
        BumpArgsTemplate::Custom(f) => {
            // Populate the site index so the closure can encode it in the
            // emitted call (e.g. `counters:add(Cref, Index+1, 1)`).
            let ctx_with_index = InstrumentContext {
                module: ctx.module.clone(),
                function: ctx.function.clone(),
                arity: ctx.arity,
                clause_index: ctx.clause_index,
                line: ctx.line,
                index,
            };
            f(&ctx_with_index)
        }
    };

    Expr::Call {
        callee: Box::new(Expr::Remote {
            module: Box::new(Expr::Atom {
                value: bump.module.clone(),
                anno: anno.clone(),
            }),
            function: Box::new(Expr::Atom {
                value: bump.function.clone(),
                anno: anno.clone(),
            }),
            anno: anno.clone(),
        }),
        args,
        anno,
    }
}

/// Descend into `exprs` for `EveryBranch` instrumentation -- inserts a bump
/// call at the start of each Case/If/Receive/Try clause body.
#[allow(clippy::too_many_arguments)]
fn instrument_exprs_if_every_branch(
    exprs: Vec<Expr>,
    bump: &BumpCall,
    module: &Atom,
    function: &Atom,
    arity: u32,
    clause_index: u32,
    line: u32,
    site_counter: &mut u32,
    do_instrument: bool,
) -> Result<Vec<Expr>, RewriteError> {
    if !do_instrument {
        return Ok(exprs);
    }
    exprs
        .into_iter()
        .map(|e| {
            instrument_expr(
                e,
                bump,
                module,
                function,
                arity,
                clause_index,
                line,
                site_counter,
            )
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn instrument_expr(
    expr: Expr,
    bump: &BumpCall,
    module: &Atom,
    function: &Atom,
    arity: u32,
    clause_index: u32,
    line: u32,
    site_counter: &mut u32,
) -> Result<Expr, RewriteError> {
    match expr {
        Expr::Case {
            subject,
            clauses,
            anno,
        } => {
            let clauses = instrument_clauses(clauses, bump, module, function, arity, site_counter)?;
            Ok(Expr::Case {
                subject,
                clauses,
                anno,
            })
        }
        Expr::If { clauses, anno } => {
            let clauses = instrument_clauses(clauses, bump, module, function, arity, site_counter)?;
            Ok(Expr::If { clauses, anno })
        }
        Expr::Receive {
            clauses,
            after_clause,
            anno,
        } => {
            let clauses = instrument_clauses(clauses, bump, module, function, arity, site_counter)?;
            Ok(Expr::Receive {
                clauses,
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
            let of_clauses =
                instrument_clauses(of_clauses, bump, module, function, arity, site_counter)?;
            let catch_clauses =
                instrument_clauses(catch_clauses, bump, module, function, arity, site_counter)?;
            Ok(Expr::Try {
                body,
                of_clauses,
                catch_clauses,
                after_body,
                anno,
            })
        }
        Expr::LambdaFun { clauses, anno } => {
            let clauses = instrument_clauses(clauses, bump, module, function, arity, site_counter)?;
            Ok(Expr::LambdaFun { clauses, anno })
        }
        Expr::NamedFun {
            name,
            clauses,
            anno,
        } => {
            let clauses = instrument_clauses(clauses, bump, module, function, arity, site_counter)?;
            Ok(Expr::NamedFun {
                name,
                clauses,
                anno,
            })
        }
        // Recurse into sub-expressions for non-branch nodes.
        Expr::Block { body, anno } => Ok(Expr::Block {
            body: instrument_exprs_if_every_branch(
                body,
                bump,
                module,
                function,
                arity,
                clause_index,
                line,
                site_counter,
                true,
            )?,
            anno,
        }),
        Expr::Call { callee, args, anno } => Ok(Expr::Call {
            callee: Box::new(instrument_expr(
                *callee,
                bump,
                module,
                function,
                arity,
                clause_index,
                line,
                site_counter,
            )?),
            args: instrument_exprs_if_every_branch(
                args,
                bump,
                module,
                function,
                arity,
                clause_index,
                line,
                site_counter,
                true,
            )?,
            anno,
        }),
        // All other expressions: pass through (no sub-branch sites to hit).
        other => Ok(other),
    }
}

fn instrument_clauses(
    clauses: Vec<Clause>,
    bump: &BumpCall,
    module: &Atom,
    function: &Atom,
    arity: u32,
    site_counter: &mut u32,
) -> Result<Vec<Clause>, RewriteError> {
    clauses
        .into_iter()
        .enumerate()
        .map(|(idx, clause)| {
            let line = clause.anno.line;
            let ctx = InstrumentContext {
                module: module.clone(),
                function: function.clone(),
                arity,
                clause_index: idx as u32,
                line,
                // `index` is set inside `make_bump_call_expr` right before
                // the Custom closure fires.
                index: 0,
            };
            let index = *site_counter;
            *site_counter += 1;
            let bump_expr = make_bump_call_expr(bump, &ctx, index, Anno::new(line));
            let mut body = vec![bump_expr];
            body.extend(clause.body);
            Ok(Clause {
                patterns: clause.patterns,
                guards: clause.guards,
                body,
                anno: clause.anno,
            })
        })
        .collect()
}
