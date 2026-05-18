//! `RenumberForBranches` pass, `BranchMap`, `BranchEntry`, and `BranchLabel`.
//!
//! Assigns synthetic line numbers to AST branch sites so each arm has a
//! stable, unique identifier downstream consumers (coverage, tracing) can
//! key on.

use rizer_erl_ast::{Clause, Expr, Form, Module, Qualifier};
use rizer_symbols::{FunctionRef, ModuleRef};

use crate::error::RewriteError;
use crate::pass::Pass;

/// Strategy for allocating synthetic line numbers.
#[derive(Debug)]
pub enum RenumberStrategy {
    /// `synthetic = original * multiplier + N`, where N is a per-line
    /// counter starting at 0 for the first branch on that source line.
    ///
    /// Default `multiplier = 1000` keeps the original line readable in
    /// the high digits; up to 999 branches per source line fit in `u32`.
    SubLine {
        /// Multiplier applied to the original line number.
        multiplier: u32,
    },
    /// Allocate from a fresh monotonic counter starting at `start_at`.
    /// Used when original-line context is not needed downstream.
    Fresh {
        /// First synthetic line number.
        start_at: u32,
    },
}

/// Assigns synthetic line numbers to branch arms in a `Module`.
///
/// Produces a rewritten `Module` via [`Pass::run`] (discards the map) or a
/// `(Module, BranchMap)` pair via [`run_and_map`](RenumberForBranches::run_and_map).
#[derive(Debug)]
pub struct RenumberForBranches {
    /// How synthetic line numbers are computed.
    pub strategy: RenumberStrategy,
}

/// Side output from the renumber pass: the synthetic-to-source mapping.
#[derive(Debug)]
pub struct BranchMap {
    /// One entry per branch arm that received a synthetic line number.
    pub entries: Vec<BranchEntry>,
}

/// A single branch arm that was assigned a synthetic line number.
#[derive(Debug)]
pub struct BranchEntry {
    /// The synthetic line number assigned to this arm.
    pub synthetic_line: u32,
    /// The original source line of the surrounding clause/case node.
    pub original_line: u32,
    /// What kind of branch arm this is.
    pub label: BranchLabel,
    /// The function this branch arm belongs to.
    pub function: FunctionRef,
}

/// What kind of branch site a `BranchEntry` describes.
///
/// v0.1 only emits `Clause` -- the canonical pipeline runs
/// `DesugarBooleanOps` first, so `andalso`/`orelse` arms reach the
/// renumber pass as `case` clauses, and per-guard arms are deferred
/// (see open question 1 in the scope doc). The `AndalsoTrue`,
/// `AndalsoFalse`, `OrelseTrue`, `OrelseFalse`, and `GuardArm`
/// variants will land alongside the consumer use cases that need
/// them; until then they would be unexercised scaffolding.
#[derive(Debug)]
pub enum BranchLabel {
    /// A `case`/`if`/function-clause arm: clause N of M.
    Clause {
        /// Zero-based clause index.
        index: u32,
        /// Total number of clauses at this node.
        total: u32,
    },
}

impl Pass for RenumberForBranches {
    fn name(&self) -> &'static str {
        "RenumberForBranches"
    }

    fn run(&self, module: Module) -> Result<Module, RewriteError> {
        let (module, _map) = self.run_and_map(module)?;
        Ok(module)
    }
}

impl RenumberForBranches {
    /// Run the pass and return both the rewritten `Module` and the `BranchMap`.
    pub fn run_and_map(&self, module: Module) -> Result<(Module, BranchMap), RewriteError> {
        let module_ref = ModuleRef::from_atom(&module.name);
        let mut map = BranchMap { entries: vec![] };
        let mut state = AllocState::new(&self.strategy);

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
                            pass: "RenumberForBranches",
                            reason: format!(
                                "function {name}/{arity} has arity > 255 \
                                 (OTP bound is 255 per erlang:fun_info/2)"
                            ),
                        })?;
                    let func_ref = FunctionRef::new(module_ref.clone(), name.clone(), arity_u8);

                    // Renumber function clauses (they are branch sites too).
                    let total = clauses.len() as u32;
                    let clauses = clauses
                        .into_iter()
                        .enumerate()
                        .map(|(idx, clause)| {
                            let original_line = clause.anno.line;
                            let synthetic = state.alloc(original_line);
                            map.entries.push(BranchEntry {
                                synthetic_line: synthetic,
                                original_line,
                                label: BranchLabel::Clause {
                                    index: idx as u32,
                                    total,
                                },
                                function: func_ref.clone(),
                            });
                            let mut anno = clause.anno.clone();
                            anno.line = synthetic;
                            let body =
                                renumber_exprs(clause.body, &func_ref, &mut state, &mut map)?;
                            Ok(rizer_erl_ast::Clause {
                                patterns: clause.patterns,
                                guards: clause.guards,
                                body,
                                anno,
                            })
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

        Ok((
            Module {
                name: module.name,
                forms,
            },
            map,
        ))
    }
}

// ---------------------------------------------------------------------------
// Internal allocation state
// ---------------------------------------------------------------------------

struct AllocState<'s> {
    strategy: &'s RenumberStrategy,
    /// For Fresh: monotonic counter.
    fresh_counter: u32,
    /// For SubLine: per-original-line sub-counter.
    sub_counters: std::collections::HashMap<u32, u32>,
}

impl<'s> AllocState<'s> {
    fn new(strategy: &'s RenumberStrategy) -> Self {
        let fresh_counter = match strategy {
            RenumberStrategy::Fresh { start_at } => *start_at,
            RenumberStrategy::SubLine { .. } => 0,
        };
        Self {
            strategy,
            fresh_counter,
            sub_counters: Default::default(),
        }
    }

    fn alloc(&mut self, original_line: u32) -> u32 {
        match self.strategy {
            RenumberStrategy::Fresh { .. } => {
                let v = self.fresh_counter;
                self.fresh_counter += 1;
                v
            }
            RenumberStrategy::SubLine { multiplier } => {
                let n = self.sub_counters.entry(original_line).or_insert(0);
                let v = original_line * multiplier + *n;
                *n += 1;
                v
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Expression-level renumbering
// ---------------------------------------------------------------------------

/// Descend into expressions and renumber branch sites (Case, If, Receive,
/// LambdaFun, NamedFun clause lists). Non-branch nodes are passed through.
fn renumber_exprs(
    exprs: Vec<Expr>,
    func: &FunctionRef,
    state: &mut AllocState<'_>,
    map: &mut BranchMap,
) -> Result<Vec<Expr>, RewriteError> {
    exprs
        .into_iter()
        .map(|e| renumber_expr(e, func, state, map))
        .collect()
}

fn renumber_expr(
    expr: Expr,
    func: &FunctionRef,
    state: &mut AllocState<'_>,
    map: &mut BranchMap,
) -> Result<Expr, RewriteError> {
    match expr {
        Expr::Case {
            subject,
            clauses,
            anno,
        } => {
            let subject = Box::new(renumber_expr(*subject, func, state, map)?);
            let total = clauses.len() as u32;
            let clauses = renumber_clauses(clauses, func, state, map, |idx| BranchLabel::Clause {
                index: idx,
                total,
            })?;
            Ok(Expr::Case {
                subject,
                clauses,
                anno,
            })
        }
        Expr::If { clauses, anno } => {
            let total = clauses.len() as u32;
            let clauses = renumber_clauses(clauses, func, state, map, |idx| BranchLabel::Clause {
                index: idx,
                total,
            })?;
            Ok(Expr::If { clauses, anno })
        }
        Expr::Receive {
            clauses,
            after_clause,
            anno,
        } => {
            let total = clauses.len() as u32;
            let clauses = renumber_clauses(clauses, func, state, map, |idx| BranchLabel::Clause {
                index: idx,
                total,
            })?;
            let after_clause = after_clause
                .map(|a| {
                    let body = renumber_exprs(a.body, func, state, map)?;
                    Ok(rizer_erl_ast::ReceiveAfter {
                        timeout: a.timeout,
                        body,
                        anno: a.anno,
                    })
                })
                .transpose()?;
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
            let body = renumber_exprs(body, func, state, map)?;
            let total_of = of_clauses.len() as u32;
            let of_clauses =
                renumber_clauses(of_clauses, func, state, map, |idx| BranchLabel::Clause {
                    index: idx,
                    total: total_of,
                })?;
            let total_catch = catch_clauses.len() as u32;
            let catch_clauses =
                renumber_clauses(catch_clauses, func, state, map, |idx| BranchLabel::Clause {
                    index: idx,
                    total: total_catch,
                })?;
            let after_body = renumber_exprs(after_body, func, state, map)?;
            Ok(Expr::Try {
                body,
                of_clauses,
                catch_clauses,
                after_body,
                anno,
            })
        }
        Expr::LambdaFun { clauses, anno } => {
            let total = clauses.len() as u32;
            let clauses = renumber_clauses(clauses, func, state, map, |idx| BranchLabel::Clause {
                index: idx,
                total,
            })?;
            Ok(Expr::LambdaFun { clauses, anno })
        }
        Expr::NamedFun {
            name,
            clauses,
            anno,
        } => {
            let total = clauses.len() as u32;
            let clauses = renumber_clauses(clauses, func, state, map, |idx| BranchLabel::Clause {
                index: idx,
                total,
            })?;
            Ok(Expr::NamedFun {
                name,
                clauses,
                anno,
            })
        }
        // Descend into non-branch containers.
        Expr::Match {
            pattern,
            expr: rhs,
            anno,
        } => Ok(Expr::Match {
            pattern,
            expr: Box::new(renumber_expr(*rhs, func, state, map)?),
            anno,
        }),
        Expr::Tuple { elements, anno } => Ok(Expr::Tuple {
            elements: renumber_exprs(elements, func, state, map)?,
            anno,
        }),
        Expr::Cons { head, tail, anno } => Ok(Expr::Cons {
            head: Box::new(renumber_expr(*head, func, state, map)?),
            tail: Box::new(renumber_expr(*tail, func, state, map)?),
            anno,
        }),
        Expr::Map { entries, anno } => Ok(Expr::Map {
            entries: renumber_map_entries(entries, func, state, map)?,
            anno,
        }),
        Expr::MapUpdate {
            base,
            entries,
            anno,
        } => Ok(Expr::MapUpdate {
            base: Box::new(renumber_expr(*base, func, state, map)?),
            entries: renumber_map_entries(entries, func, state, map)?,
            anno,
        }),
        Expr::Bin { elements, anno } => {
            let elements = elements
                .into_iter()
                .map(|el| {
                    Ok(rizer_erl_ast::BinElement {
                        value: Box::new(renumber_expr(*el.value, func, state, map)?),
                        size: el.size,
                        type_specs: el.type_specs,
                        anno: el.anno,
                    })
                })
                .collect::<Result<Vec<_>, RewriteError>>()?;
            Ok(Expr::Bin { elements, anno })
        }
        Expr::Record {
            base,
            name,
            fields,
            anno,
        } => {
            let fields = fields
                .into_iter()
                .map(|fi| {
                    Ok(rizer_erl_ast::RecordFieldInit {
                        name: fi.name,
                        value: renumber_expr(fi.value, func, state, map)?,
                        anno: fi.anno,
                    })
                })
                .collect::<Result<Vec<_>, RewriteError>>()?;
            Ok(Expr::Record {
                base,
                name,
                fields,
                anno,
            })
        }
        Expr::RecordFieldAccess {
            base,
            name,
            field,
            anno,
        } => Ok(Expr::RecordFieldAccess {
            base: Box::new(renumber_expr(*base, func, state, map)?),
            name,
            field,
            anno,
        }),
        Expr::BinOp {
            op,
            left,
            right,
            anno,
        } => Ok(Expr::BinOp {
            op,
            left: Box::new(renumber_expr(*left, func, state, map)?),
            right: Box::new(renumber_expr(*right, func, state, map)?),
            anno,
        }),
        Expr::UnaryOp { op, operand, anno } => Ok(Expr::UnaryOp {
            op,
            operand: Box::new(renumber_expr(*operand, func, state, map)?),
            anno,
        }),
        Expr::Call { callee, args, anno } => Ok(Expr::Call {
            callee: Box::new(renumber_expr(*callee, func, state, map)?),
            args: renumber_exprs(args, func, state, map)?,
            anno,
        }),
        Expr::Remote {
            module,
            function,
            anno,
        } => Ok(Expr::Remote {
            module: Box::new(renumber_expr(*module, func, state, map)?),
            function: Box::new(renumber_expr(*function, func, state, map)?),
            anno,
        }),
        Expr::LocalFun {
            module,
            name,
            arity,
            anno,
        } => Ok(Expr::LocalFun {
            module: module
                .map(|m| renumber_expr(*m, func, state, map).map(Box::new))
                .transpose()?,
            name,
            arity,
            anno,
        }),
        Expr::Catch { expr: inner, anno } => Ok(Expr::Catch {
            expr: Box::new(renumber_expr(*inner, func, state, map)?),
            anno,
        }),
        Expr::Block { body, anno } => Ok(Expr::Block {
            body: renumber_exprs(body, func, state, map)?,
            anno,
        }),
        Expr::Maybe {
            body,
            else_clauses,
            anno,
        } => {
            let body = renumber_exprs(body, func, state, map)?;
            let total = else_clauses.len() as u32;
            let else_clauses = renumber_clauses(else_clauses, func, state, map, |idx| {
                BranchLabel::Clause { index: idx, total }
            })?;
            Ok(Expr::Maybe {
                body,
                else_clauses,
                anno,
            })
        }
        Expr::MaybeMatch {
            pattern,
            expr: rhs,
            anno,
        } => Ok(Expr::MaybeMatch {
            pattern,
            expr: Box::new(renumber_expr(*rhs, func, state, map)?),
            anno,
        }),
        Expr::Lc {
            elements,
            qualifiers,
            anno,
        } => Ok(Expr::Lc {
            elements: renumber_exprs(elements, func, state, map)?,
            qualifiers: renumber_qualifiers(qualifiers, func, state, map)?,
            anno,
        }),
        Expr::Bc {
            element,
            qualifiers,
            anno,
        } => Ok(Expr::Bc {
            element: Box::new(renumber_expr(*element, func, state, map)?),
            qualifiers: renumber_qualifiers(qualifiers, func, state, map)?,
            anno,
        }),
        Expr::Mc {
            entries,
            qualifiers,
            anno,
        } => Ok(Expr::Mc {
            entries: renumber_map_entries(entries, func, state, map)?,
            qualifiers: renumber_qualifiers(qualifiers, func, state, map)?,
            anno,
        }),
        // Leaves.
        other => Ok(other),
    }
}

fn renumber_clauses<F>(
    clauses: Vec<Clause>,
    func: &FunctionRef,
    state: &mut AllocState<'_>,
    map: &mut BranchMap,
    label_fn: F,
) -> Result<Vec<Clause>, RewriteError>
where
    F: Fn(u32) -> BranchLabel,
{
    clauses
        .into_iter()
        .enumerate()
        .map(|(idx, clause)| {
            let original_line = clause.anno.line;
            let synthetic = state.alloc(original_line);
            map.entries.push(BranchEntry {
                synthetic_line: synthetic,
                original_line,
                label: label_fn(idx as u32),
                function: func.clone(),
            });
            let mut anno = clause.anno.clone();
            anno.line = synthetic;
            let body = renumber_exprs(clause.body, func, state, map)?;
            Ok(Clause {
                patterns: clause.patterns,
                guards: clause.guards,
                body,
                anno,
            })
        })
        .collect()
}

fn renumber_map_entries(
    entries: Vec<rizer_erl_ast::MapEntry>,
    func: &FunctionRef,
    state: &mut AllocState<'_>,
    map: &mut BranchMap,
) -> Result<Vec<rizer_erl_ast::MapEntry>, RewriteError> {
    entries
        .into_iter()
        .map(|e| {
            Ok(rizer_erl_ast::MapEntry {
                kind: e.kind,
                key: renumber_expr(e.key, func, state, map)?,
                value: renumber_expr(e.value, func, state, map)?,
                anno: e.anno,
            })
        })
        .collect()
}

fn renumber_qualifiers(
    qualifiers: Vec<Qualifier>,
    func: &FunctionRef,
    state: &mut AllocState<'_>,
    map: &mut BranchMap,
) -> Result<Vec<Qualifier>, RewriteError> {
    qualifiers
        .into_iter()
        .map(|q| renumber_qualifier(q, func, state, map))
        .collect()
}

fn renumber_qualifier(
    q: Qualifier,
    func: &FunctionRef,
    state: &mut AllocState<'_>,
    map: &mut BranchMap,
) -> Result<Qualifier, RewriteError> {
    match q {
        Qualifier::Generate {
            strict,
            pattern,
            expr,
            anno,
        } => Ok(Qualifier::Generate {
            strict,
            pattern: Box::new(renumber_expr(*pattern, func, state, map)?),
            expr: Box::new(renumber_expr(*expr, func, state, map)?),
            anno,
        }),
        Qualifier::BinGenerate {
            strict,
            pattern,
            expr,
            anno,
        } => Ok(Qualifier::BinGenerate {
            strict,
            pattern: Box::new(renumber_expr(*pattern, func, state, map)?),
            expr: Box::new(renumber_expr(*expr, func, state, map)?),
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
            key_pattern: Box::new(renumber_expr(*key_pattern, func, state, map)?),
            value_pattern: Box::new(renumber_expr(*value_pattern, func, state, map)?),
            expr: Box::new(renumber_expr(*expr, func, state, map)?),
            anno,
        }),
        Qualifier::Zip { qualifiers, anno } => Ok(Qualifier::Zip {
            qualifiers: renumber_qualifiers(qualifiers, func, state, map)?,
            anno,
        }),
        Qualifier::Filter { expr, anno } => Ok(Qualifier::Filter {
            expr: Box::new(renumber_expr(*expr, func, state, map)?),
            anno,
        }),
    }
}
