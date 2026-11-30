//! `Instrument` pass: inserts counter-bump calls at selected sites.
//!
//! Inserts a `Call` expression at the start of each selected clause body,
//! or before each statement with a new source line (`EveryLine`).
//! Guard positions are skipped: arbitrary `M:F` calls are not legal in
//! guards.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

use crate::erl_ast::{
    Anno, BinElement, Clause, Expr, Form, MapEntry, Module, Qualifier, ReceiveAfter,
    RecordFieldInit,
};
use erly_symbols::{Atom, FunctionRef, ModuleRef};

use crate::erl_rewrite::branch::BranchKind;
use crate::erl_rewrite::error::RewriteError;
use crate::erl_rewrite::pass::Pass;
use crate::erl_rewrite::walk::walk_expr_bottom_up;

static COVER_ATOM: LazyLock<Atom> = LazyLock::new(|| Atom::known("cover"));
static PERSISTENT_TERM_ATOM: LazyLock<Atom> = LazyLock::new(|| Atom::known("persistent_term"));
static GET_ATOM: LazyLock<Atom> = LazyLock::new(|| Atom::known("get"));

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
    /// Modern OTP cover-distributed shape:
    /// `counters:add(persistent_term:get({cover, Mod}), Index, 1)` where
    /// `Index` is the site's one-based `counters` slot.
    ///
    /// Emits the counter reference inline via `persistent_term:get({cover, Mod})`
    /// (where `Mod` is the module being instrumented), matching OTP's
    /// `cover.erl::patch_code1/2` distributed mode. This avoids requiring
    /// an ambient `Cref` variable in scope at every bump site and prevents
    /// silent reference to a user-defined `Cref` binding. The zero-based
    /// site ordinal translates to `Index + 1` because `counters` positions
    /// are one-based; `Custom` closures instead see the raw zero-based
    /// [`InstrumentContext::index`] and translate at their own boundary.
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
    /// Zero-based clause index of the arm this site belongs to, within its
    /// branch node. For a function-clause-head bump this is the clause index
    /// within the function; for a `case`/`if`/... arm it is the arm index
    /// within that branch node.
    pub clause_index: u32,
    /// Source line of the arm clause this site belongs to.
    pub line: u32,
    /// Global zero-based per-site index across the whole module (in emission
    /// order). Populated before the closure is invoked so custom counter sinks
    /// (e.g. `counters:add(persistent_term:get({cover, M}), Index+1, 1)`) can
    /// encode the site's position without maintaining their own counter.
    pub index: u32,
    /// Total number of arms (clauses) at the branch node this site belongs to.
    /// For a function-clause-head bump this is the function's clause count.
    /// `0` for a line site (`EveryLine`), which has no branch node.
    pub arm_total: u32,
    /// Source line of the branch *node* this site belongs to (e.g. the `case`
    /// keyword line), distinct from the per-arm [`line`](Self::line). For a
    /// function-clause-head bump this is the function form's line; for a line
    /// site (`EveryLine`) it equals [`line`](Self::line).
    pub branch_node_line: u32,
    /// What kind of branch node this site belongs to, or `None` for a line
    /// site (`EveryLine`), which is not a branch.
    pub branch_kind: Option<BranchKind>,
    /// The arm clause's `Anno` `generated` flag (compiler-synthesised arm).
    /// `false` for a line site (`EveryLine`).
    pub generated: bool,
}

/// Which sites in the module to instrument.
pub enum InstrumentSite {
    /// Instrument every function-clause body.
    EveryClauseBody,
    /// Instrument every branch arm (`case` / `if` clause body).
    EveryBranch,
    /// Statement-level line coverage: insert a bump before each expression
    /// whose source line is new within its immediately enclosing body
    /// sequence (deduped per line per body sequence).
    ///
    /// Covers all body sequences evaluated as statement sequences:
    /// - function clause bodies,
    /// - `case` / `if` / `receive` / `try` (of / catch / after) clause bodies,
    /// - `begin ... end` block bodies,
    /// - `maybe ... end` bodies and `else` clause bodies,
    /// - `receive after` timeout bodies,
    /// - `fun` / named-fun clause bodies,
    ///
    /// Recursion is complete: nested body-bearing constructs each get
    /// their own independent line-dedup set so no line is counted twice
    /// within one sequence. This includes body-bearing constructs nested
    /// inside ordinary expression carriers: `sys_coverage.erl::munge_expr`
    /// descends into the evaluated children of `match`, `tuple`, `cons`,
    /// map and record construction, operators, calls (callee and
    /// arguments), and bitstring elements, and this pass does the same.
    /// Positions OTP does not munge are likewise left alone: record
    /// field-access bases (`Expr#r.f`), `#r.f` record indexes, `fun M:F/A`
    /// reference slots, and patterns outside `match` / `maybe_match`.
    ///
    /// Comprehension result-expressions (`Lc` / `Bc` / `Mc`) are single
    /// expressions or map entries, not statement sequences; they are not
    /// treated as body sequences. The pass descends into the expression-position
    /// children of each qualifier: generator source expressions (right-hand side
    /// of `<-` / `<=` / map `<-`) and filter expressions. Generator patterns
    /// (LHS) are pattern position and are not descended into. This matches
    /// `sys_coverage.erl::munge_qualifiers`.
    ///
    /// `ctx.line` in the `Custom` closure carries the source line of the
    /// bump being emitted; `ctx.index` is the global per-site counter
    /// (monotonically increasing across the whole module in emission order).
    EveryLine,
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

                    let func_clause_total = clauses.len() as u32;
                    let clauses = clauses
                        .into_iter()
                        .enumerate()
                        .map(|(clause_idx, clause)| {
                            // EveryLine: per-line dedup over the clause body;
                            // recurse into nested body-bearing constructs.
                            // This runs independently of EveryBranch and the
                            // clause-head bump -- all three compose.
                            // OTP's sys_coverage.erl munge_body / munge_clauses
                            // family applies both line and branch coverage
                            // simultaneously without short-circuiting.
                            let body = if self.is_every_line() {
                                instrument_body_every_line(
                                    clause.body,
                                    &self.bump_call,
                                    &module_atom,
                                    &name,
                                    arity,
                                    clause_idx as u32,
                                    &mut site_counter,
                                    &mut HashSet::new(),
                                )?
                            } else {
                                clause.body
                            };

                            // EveryBranch instruments the arms of every branch
                            // node found anywhere in the clause body, via the
                            // canonical exhaustive walker (nested branches
                            // included). The function-clause head itself is not
                            // a branch node here -- that is the head bump below.
                            // Runs after EveryLine so both passes compose.
                            let body = if self.is_every_branch() {
                                instrument_branch_arms_in_body(
                                    body,
                                    &self.bump_call,
                                    &module_atom,
                                    &name,
                                    arity,
                                    &mut site_counter,
                                )?
                            } else {
                                body
                            };

                            // Function-clause-head bump (EveryClauseBody /
                            // Functions / SpecificClauses). Emitted -- and its
                            // site index assigned -- after line/branch body
                            // instrumentation, prepended to the fully-walked
                            // body so it is first at runtime.
                            let head_bump = if self.should_instrument_clause(
                                &func_ref,
                                clause_idx as u32,
                                &module_atom,
                                arity,
                            )? {
                                let ctx = InstrumentContext {
                                    module: module_atom.clone(),
                                    function: name.clone(),
                                    arity,
                                    clause_index: clause_idx as u32,
                                    line: clause.anno.line,
                                    index: 0,
                                    arm_total: func_clause_total,
                                    branch_node_line: anno.line,
                                    branch_kind: Some(BranchKind::Function),
                                    generated: clause.anno.generated,
                                };
                                Some(self.make_bump_call(&ctx, &mut site_counter))
                            } else {
                                None
                            };

                            let body = match head_bump {
                                Some(bump) => {
                                    let mut prefixed = vec![bump];
                                    prefixed.extend(body);
                                    prefixed
                                }
                                None => body,
                            };

                            Ok(Clause {
                                patterns: clause.patterns,
                                guards: clause.guards,
                                body,
                                anno: clause.anno,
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

    fn is_every_line(&self) -> bool {
        self.sites
            .iter()
            .any(|s| matches!(s, InstrumentSite::EveryLine))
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
                // EveryBranch and EveryLine instrument the clause body (branch
                // arms / line sites), not the function-clause head; they
                // contribute nothing to the head-bump decision here.
                InstrumentSite::EveryBranch => {}
                InstrumentSite::EveryLine => {}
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
            // OTP cover.erl distributed mode (patch_code1/2, lines 2270-2277):
            // counters:add(persistent_term:get({cover, Mod}), Index, 1).
            // The counter reference is embedded inline to avoid requiring an
            // ambient `Cref` binding and to prevent silent capture of any
            // user-defined variable of the same name. `counters` slots are
            // one-based (`counters.erl`), so the zero-based site ordinal
            // translates to `index + 1` at this API boundary; the
            // `InstrumentContext::index` handed to `Custom` closures stays
            // zero-based and callers add the one themselves.
            let cover_key = Expr::Tuple {
                elements: vec![
                    Expr::Atom {
                        value: LazyLock::force(&COVER_ATOM).clone(),
                        anno: anno.clone(),
                    },
                    Expr::Atom {
                        value: ctx.module.clone(),
                        anno: anno.clone(),
                    },
                ],
                anno: anno.clone(),
            };
            let get_cref = Expr::Call {
                callee: Box::new(Expr::Remote {
                    module: Box::new(Expr::Atom {
                        value: LazyLock::force(&PERSISTENT_TERM_ATOM).clone(),
                        anno: anno.clone(),
                    }),
                    function: Box::new(Expr::Atom {
                        value: LazyLock::force(&GET_ATOM).clone(),
                        anno: anno.clone(),
                    }),
                    anno: anno.clone(),
                }),
                args: vec![cover_key],
                anno: anno.clone(),
            };
            vec![
                get_cref,
                Expr::Integer {
                    value: i64::from(index) + 1,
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
                arm_total: ctx.arm_total,
                branch_node_line: ctx.branch_node_line,
                branch_kind: ctx.branch_kind,
                generated: ctx.generated,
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

/// `EveryBranch` instrumentation for a function-clause body.
///
/// Walks `exprs` with the canonical exhaustive walker
/// [`walk_expr_bottom_up`](crate::erl_rewrite::walk::walk_expr_bottom_up): every `Expr`
/// variant is descended into (children first), so a branch node nested in a
/// tuple, a `Match` RHS, a `receive ... after` body, a `Maybe`, or inside
/// another branch's arm body is reached and instrumented; the nested-branch
/// gap of the old hand-rolled walk is closed by construction.
///
/// When the walker hands back a branch node, [`instrument_branch_node`]
/// prepends a counter bump to each arm. Because the walk is bottom-up,
/// inner branches are already instrumented before the enclosing branch's
/// arms are wrapped; site indices are assigned in post-order, consistently
/// with the order the bumps are inserted.
fn instrument_branch_arms_in_body(
    exprs: Vec<Expr>,
    bump: &BumpCall,
    module: &Atom,
    function: &Atom,
    arity: u32,
    site_counter: &mut u32,
) -> Result<Vec<Expr>, RewriteError> {
    let mut f = |expr: Expr| -> Result<Expr, RewriteError> {
        instrument_branch_node(expr, bump, module, function, arity, site_counter)
    };
    exprs
        .into_iter()
        .map(|e| walk_expr_bottom_up(e, &mut f))
        .collect()
}

/// If `expr` is a branch node, prepend a counter bump to each arm of each
/// of its arm families; otherwise return it unchanged. The walker has
/// already recursed into children, so this only handles the node-local arm
/// wrapping. A `try` node contributes two families (`of` arms as
/// [`BranchKind::Try`], `catch` arms as [`BranchKind::TryCatch`]); the
/// other branch kinds each cover one node kind.
fn instrument_branch_node(
    expr: Expr,
    bump: &BumpCall,
    module: &Atom,
    function: &Atom,
    arity: u32,
    site_counter: &mut u32,
) -> Result<Expr, RewriteError> {
    match expr {
        Expr::Case {
            subject,
            clauses,
            anno,
        } => {
            let clauses = instrument_branch_arms(
                clauses,
                BranchKind::Case,
                anno.line,
                bump,
                module,
                function,
                arity,
                site_counter,
            );
            Ok(Expr::Case {
                subject,
                clauses,
                anno,
            })
        }
        Expr::If { clauses, anno } => {
            let clauses = instrument_branch_arms(
                clauses,
                BranchKind::If,
                anno.line,
                bump,
                module,
                function,
                arity,
                site_counter,
            );
            Ok(Expr::If { clauses, anno })
        }
        Expr::Receive {
            clauses,
            after_clause,
            anno,
        } => {
            // The message-matching arms are branch arms; the `after` timeout
            // body is a single fall-through, not a selectable arm.
            let clauses = instrument_branch_arms(
                clauses,
                BranchKind::Receive,
                anno.line,
                bump,
                module,
                function,
                arity,
                site_counter,
            );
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
            // A `try` node carries two independent arm families; each is
            // its own branch site with its own kind so downstream readers
            // can tell an `of` arm from a `catch` arm of the same node.
            let of_clauses = instrument_branch_arms(
                of_clauses,
                BranchKind::Try,
                anno.line,
                bump,
                module,
                function,
                arity,
                site_counter,
            );
            let catch_clauses = instrument_branch_arms(
                catch_clauses,
                BranchKind::TryCatch,
                anno.line,
                bump,
                module,
                function,
                arity,
                site_counter,
            );
            Ok(Expr::Try {
                body,
                of_clauses,
                catch_clauses,
                after_body,
                anno,
            })
        }
        Expr::LambdaFun { clauses, anno } => {
            let clauses = instrument_branch_arms(
                clauses,
                BranchKind::Fun,
                anno.line,
                bump,
                module,
                function,
                arity,
                site_counter,
            );
            Ok(Expr::LambdaFun { clauses, anno })
        }
        Expr::NamedFun {
            name,
            clauses,
            anno,
        } => {
            let clauses = instrument_branch_arms(
                clauses,
                BranchKind::NamedFun,
                anno.line,
                bump,
                module,
                function,
                arity,
                site_counter,
            );
            Ok(Expr::NamedFun {
                name,
                clauses,
                anno,
            })
        }
        // `maybe Body [else ElseClauses] end` (OTP 25+, default in OTP 27).
        // Per sys_coverage.erl:557-560, else-clauses are instrumented as
        // branch arms via munge_clauses. The main maybe body is NOT a branch
        // arm (it is the linear success path); only the else arms each get a
        // per-arm bump. The walker has already descended into children, so the
        // maybe body's nested branch nodes are already handled.
        Expr::Maybe {
            body,
            else_clauses,
            anno,
        } => {
            let else_clauses = instrument_branch_arms(
                else_clauses,
                BranchKind::Maybe,
                anno.line,
                bump,
                module,
                function,
                arity,
                site_counter,
            );
            Ok(Expr::Maybe {
                body,
                else_clauses,
                anno,
            })
        }
        // Non-branch node: the walker already descended into its children.
        other => Ok(other),
    }
}

/// Prepend a counter bump to each arm of a branch node, building the per-arm
/// [`InstrumentContext`] from the branch node's kind/line and the arm's index,
/// line, and `generated` flag.
#[allow(clippy::too_many_arguments)]
fn instrument_branch_arms(
    clauses: Vec<Clause>,
    branch_kind: BranchKind,
    branch_node_line: u32,
    bump: &BumpCall,
    module: &Atom,
    function: &Atom,
    arity: u32,
    site_counter: &mut u32,
) -> Vec<Clause> {
    let arm_total = clauses.len() as u32;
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
                arm_total,
                branch_node_line,
                branch_kind: Some(branch_kind),
                generated: clause.anno.generated,
            };
            let index = *site_counter;
            *site_counter += 1;
            let bump_expr = make_bump_call_expr(bump, &ctx, index, Anno::new(line));
            let mut body = vec![bump_expr];
            body.extend(clause.body);
            Clause {
                patterns: clause.patterns,
                guards: clause.guards,
                body,
                anno: clause.anno,
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// EveryLine helpers
// ---------------------------------------------------------------------------

/// Instrument `exprs` as a statement-sequence body for `EveryLine`: before
/// each expression whose source line is new in `seen_lines`, emit a bump
/// call whose `ctx.line` is that line; then recurse into the expression for
/// nested body-bearing constructs.
///
/// `seen_lines` is the dedup set for the *current* body sequence only; the
/// caller allocates a fresh `HashSet` per body so line dedup is local to
/// each sequence.
#[allow(clippy::too_many_arguments)]
fn instrument_body_every_line(
    exprs: Vec<Expr>,
    bump: &BumpCall,
    module: &Atom,
    function: &Atom,
    arity: u32,
    clause_index: u32,
    site_counter: &mut u32,
    seen_lines: &mut HashSet<u32>,
) -> Result<Vec<Expr>, RewriteError> {
    let mut out = Vec::with_capacity(exprs.len() * 2);
    for expr in exprs {
        let line = expr.anno().line;
        // No `line > 0` guard: OTP's munge_body (sys_coverage.erl:297-311)
        // bumps every new line including 0. Line 0 marks compiler-generated
        // expressions (e.g. the ?BLOCK macro uses erl_anno:new(0)), and OTP
        // gives them coverage too.
        if seen_lines.insert(line) {
            // First occurrence of this line in the current sequence.
            let ctx = InstrumentContext {
                module: module.clone(),
                function: function.clone(),
                arity,
                clause_index,
                line,
                index: 0,
                // A line site is not a branch arm.
                arm_total: 0,
                branch_node_line: line,
                branch_kind: None,
                generated: false,
            };
            let index = *site_counter;
            *site_counter += 1;
            out.push(make_bump_call_expr(bump, &ctx, index, Anno::new(line)));
        }
        out.push(instrument_expr_every_line(
            expr,
            bump,
            module,
            function,
            arity,
            clause_index,
            site_counter,
        )?);
    }
    Ok(out)
}

/// Recurse into nested body-bearing constructs inside `expr` for `EveryLine`.
///
/// Each distinct body sequence gets its own fresh `seen_lines` set so line
/// dedup is independent per body.
#[allow(clippy::too_many_arguments)]
fn instrument_expr_every_line(
    expr: Expr,
    bump: &BumpCall,
    module: &Atom,
    function: &Atom,
    arity: u32,
    clause_index: u32,
    site_counter: &mut u32,
) -> Result<Expr, RewriteError> {
    match expr {
        Expr::Case {
            subject,
            clauses,
            anno,
        } => {
            // OTP's munge_expr for `{'case',A,Expr,Cs}` munges the subject
            // expression before the clauses (sys_coverage.erl:528-537), so
            // body-bearing constructs inside the subject get line sites.
            let subject = Box::new(instrument_expr_every_line(
                *subject,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
            )?);
            let clauses = instrument_clauses_every_line(
                clauses,
                bump,
                module,
                function,
                arity,
                site_counter,
            )?;
            Ok(Expr::Case {
                subject,
                clauses,
                anno,
            })
        }
        Expr::If { clauses, anno } => {
            let clauses = instrument_clauses_every_line(
                clauses,
                bump,
                module,
                function,
                arity,
                site_counter,
            )?;
            Ok(Expr::If { clauses, anno })
        }
        Expr::Receive {
            clauses,
            after_clause,
            anno,
        } => {
            let clauses = instrument_clauses_every_line(
                clauses,
                bump,
                module,
                function,
                arity,
                site_counter,
            )?;
            let after_clause = after_clause
                .map(|ra| {
                    // OTP's munge_expr for `{'receive',_,Clauses,Expr,Body}`
                    // descends into the timeout expression `Expr` via munge_expr
                    // (sys_coverage.erl:541-546), reaching any body-bearing
                    // sub-construct on a different line, before munging the body.
                    let timeout = Box::new(instrument_expr_every_line(
                        *ra.timeout,
                        bump,
                        module,
                        function,
                        arity,
                        clause_index,
                        site_counter,
                    )?);
                    let body = instrument_body_every_line(
                        ra.body,
                        bump,
                        module,
                        function,
                        arity,
                        clause_index,
                        site_counter,
                        &mut HashSet::new(),
                    )?;
                    Ok::<ReceiveAfter, RewriteError>(ReceiveAfter {
                        timeout,
                        body,
                        ..ra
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
            let body = instrument_body_every_line(
                body,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
                &mut HashSet::new(),
            )?;
            let of_clauses = instrument_clauses_every_line(
                of_clauses,
                bump,
                module,
                function,
                arity,
                site_counter,
            )?;
            let catch_clauses = instrument_clauses_every_line(
                catch_clauses,
                bump,
                module,
                function,
                arity,
                site_counter,
            )?;
            let after_body = instrument_body_every_line(
                after_body,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
                &mut HashSet::new(),
            )?;
            Ok(Expr::Try {
                body,
                of_clauses,
                catch_clauses,
                after_body,
                anno,
            })
        }
        Expr::Block { body, anno } => {
            let body = instrument_body_every_line(
                body,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
                &mut HashSet::new(),
            )?;
            Ok(Expr::Block { body, anno })
        }
        Expr::Maybe {
            body,
            else_clauses,
            anno,
        } => {
            let body = instrument_body_every_line(
                body,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
                &mut HashSet::new(),
            )?;
            let else_clauses = instrument_clauses_every_line(
                else_clauses,
                bump,
                module,
                function,
                arity,
                site_counter,
            )?;
            Ok(Expr::Maybe {
                body,
                else_clauses,
                anno,
            })
        }
        Expr::LambdaFun { clauses, anno } => {
            let clauses = instrument_clauses_every_line(
                clauses,
                bump,
                module,
                function,
                arity,
                site_counter,
            )?;
            Ok(Expr::LambdaFun { clauses, anno })
        }
        Expr::NamedFun {
            name,
            clauses,
            anno,
        } => {
            let clauses = instrument_clauses_every_line(
                clauses,
                bump,
                module,
                function,
                arity,
                site_counter,
            )?;
            Ok(Expr::NamedFun {
                name,
                clauses,
                anno,
            })
        }
        // Comprehensions: descend into qualifier source expressions and
        // filter expressions, and into the head element(s).
        // OTP's sys_coverage.erl munge_qualifiers (lines 640-673) does the
        // same: every generator source (`Expr` on the right of `<-` / `<=` /
        // `<-` for map generators) is munged via munge_expr, and filter
        // expressions are munged via munge_expr.  The generator pattern (LHS)
        // is a pattern, not an expression, and is not descended into.
        Expr::Lc {
            elements,
            qualifiers,
            anno,
        } => {
            // OTP wraps the comprehension head in `?BLOCK1` so the head's own
            // source line gets a bump (sys_coverage.erl:624). Each result
            // element is a head expression.
            let elements = elements
                .into_iter()
                .map(|e| {
                    instrument_comprehension_head(
                        e,
                        bump,
                        module,
                        function,
                        arity,
                        clause_index,
                        site_counter,
                    )
                })
                .collect::<Result<Vec<_>, RewriteError>>()?;
            let qualifiers = instrument_qualifiers_every_line(
                qualifiers,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
            )?;
            Ok(Expr::Lc {
                elements,
                qualifiers,
                anno,
            })
        }
        Expr::Bc {
            element,
            qualifiers,
            anno,
        } => {
            // Head wrapped in `?BLOCK1` for a head-line bump (see Lc above);
            // OTP's munge_expr for `bc` calls `munge_expr(?BLOCK1(Expr))`.
            let element = Box::new(instrument_comprehension_head(
                *element,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
            )?);
            let qualifiers = instrument_qualifiers_every_line(
                qualifiers,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
            )?;
            Ok(Expr::Bc {
                element,
                qualifiers,
                anno,
            })
        }
        Expr::Mc {
            entries,
            qualifiers,
            anno,
        } => {
            // OTP's munge_comprehension for a map head wraps BOTH the key and
            // the value in `?BLOCK` so each gets a head-line bump
            // (sys_coverage.erl: `munge_comprehension({map_field_assoc,...})`).
            let entries = entries
                .into_iter()
                .map(|e| {
                    Ok(MapEntry {
                        key: instrument_comprehension_head(
                            e.key,
                            bump,
                            module,
                            function,
                            arity,
                            clause_index,
                            site_counter,
                        )?,
                        value: instrument_comprehension_head(
                            e.value,
                            bump,
                            module,
                            function,
                            arity,
                            clause_index,
                            site_counter,
                        )?,
                        kind: e.kind,
                        anno: e.anno,
                    })
                })
                .collect::<Result<Vec<_>, RewriteError>>()?;
            let qualifiers = instrument_qualifiers_every_line(
                qualifiers,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
            )?;
            Ok(Expr::Mc {
                entries,
                qualifiers,
                anno,
            })
        }
        // `catch Expr`: OTP's munge_expr recurses into the caught expression
        // (sys_coverage.erl:504-506: munge_expr({'catch',Anno,Expr}, ...) ->
        // munge_expr(Expr, ...)), so any body-bearing construct nested inside
        // the catch argument (a case, if, begin..end, try) gets instrumented.
        Expr::Catch { expr: inner, anno } => {
            let inner = Box::new(instrument_expr_every_line(
                *inner,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
            )?);
            Ok(Expr::Catch { expr: inner, anno })
        }
        // Ordinary expression carriers: OTP's `munge_expr` descends into
        // their evaluated children (sys_coverage.erl:457-515), so body-
        // bearing constructs nested inside them still get line sites.
        // Each child goes through [`instrument_expr_every_line`], keeping
        // body-sequence handling and the guard-position distinction intact.
        Expr::Match {
            pattern,
            expr,
            anno,
        } => {
            // OTP munges both sides of `=`; the LHS is only ever walked
            // (legal bodies like `(begin .. end) = X` need descent), never
            // bumped as a pattern.
            let pattern = Box::new(instrument_expr_every_line(
                *pattern,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
            )?);
            let expr = Box::new(instrument_expr_every_line(
                *expr,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
            )?);
            Ok(Expr::Match {
                pattern,
                expr,
                anno,
            })
        }
        Expr::MaybeMatch {
            pattern,
            expr,
            anno,
        } => {
            let pattern = Box::new(instrument_expr_every_line(
                *pattern,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
            )?);
            let expr = Box::new(instrument_expr_every_line(
                *expr,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
            )?);
            Ok(Expr::MaybeMatch {
                pattern,
                expr,
                anno,
            })
        }
        Expr::Tuple { elements, anno } => {
            let elements = elements
                .into_iter()
                .map(|e| {
                    instrument_expr_every_line(
                        e,
                        bump,
                        module,
                        function,
                        arity,
                        clause_index,
                        site_counter,
                    )
                })
                .collect::<Result<Vec<_>, RewriteError>>()?;
            Ok(Expr::Tuple { elements, anno })
        }
        // A list's tails are instrumented in a loop, so its length costs
        // no stack.
        Expr::Cons { head, tail, anno } => {
            let mut instrument = |expr| {
                instrument_expr_every_line(
                    expr,
                    bump,
                    module,
                    function,
                    arity,
                    clause_index,
                    site_counter,
                )
            };
            let mut cells = vec![(instrument(*head)?, anno)];
            let mut rest = *tail;
            while let Expr::Cons { head, tail, anno } = rest {
                cells.push((instrument(*head)?, anno));
                rest = *tail;
            }
            let last = instrument(rest)?;
            Ok(cells
                .into_iter()
                .rev()
                .fold(last, |tail, (head, anno)| Expr::Cons {
                    head: Box::new(head),
                    tail: Box::new(tail),
                    anno,
                }))
        }
        Expr::Map { entries, anno } => {
            let entries = instrument_map_entries_every_line(
                entries,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
            )?;
            Ok(Expr::Map { entries, anno })
        }
        Expr::MapUpdate {
            base,
            entries,
            anno,
        } => {
            let base = Box::new(instrument_expr_every_line(
                *base,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
            )?);
            let entries = instrument_map_entries_every_line(
                entries,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
            )?;
            Ok(Expr::MapUpdate {
                base,
                entries,
                anno,
            })
        }
        Expr::Bin { elements, anno } => {
            let elements = elements
                .into_iter()
                .map(|el| {
                    Ok(BinElement {
                        // OTP's bin_element arm munges both the value and
                        // the size expression (sys_coverage.erl:507-515).
                        value: Box::new(instrument_expr_every_line(
                            *el.value,
                            bump,
                            module,
                            function,
                            arity,
                            clause_index,
                            site_counter,
                        )?),
                        size: el
                            .size
                            .map(|sz| {
                                instrument_expr_every_line(
                                    *sz,
                                    bump,
                                    module,
                                    function,
                                    arity,
                                    clause_index,
                                    site_counter,
                                )
                            })
                            .transpose()?
                            .map(Box::new),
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
            // OTP's record arm munges the update base and each field's
            // value; field names are atoms, not expressions.
            let base = base
                .map(|b| {
                    instrument_expr_every_line(
                        *b,
                        bump,
                        module,
                        function,
                        arity,
                        clause_index,
                        site_counter,
                    )
                })
                .transpose()?
                .map(Box::new);
            let fields = fields
                .into_iter()
                .map(|f| {
                    Ok(RecordFieldInit {
                        name: f.name,
                        value: instrument_expr_every_line(
                            f.value,
                            bump,
                            module,
                            function,
                            arity,
                            clause_index,
                            site_counter,
                        )?,
                        anno: f.anno,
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
        Expr::BinOp {
            op,
            left,
            right,
            anno,
        } => {
            let left = Box::new(instrument_expr_every_line(
                *left,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
            )?);
            let right = Box::new(instrument_expr_every_line(
                *right,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
            )?);
            Ok(Expr::BinOp {
                op,
                left,
                right,
                anno,
            })
        }
        Expr::UnaryOp { op, operand, anno } => {
            let operand = Box::new(instrument_expr_every_line(
                *operand,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
            )?);
            Ok(Expr::UnaryOp { op, operand, anno })
        }
        Expr::Call { callee, args, anno } => {
            let callee = Box::new(instrument_expr_every_line(
                *callee,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
            )?);
            let args = args
                .into_iter()
                .map(|a| {
                    instrument_expr_every_line(
                        a,
                        bump,
                        module,
                        function,
                        arity,
                        clause_index,
                        site_counter,
                    )
                })
                .collect::<Result<Vec<_>, RewriteError>>()?;
            Ok(Expr::Call { callee, args, anno })
        }
        Expr::Remote {
            module: m,
            function: fun,
            anno,
        } => {
            // Reached through a Call callee: OTP munges the remote's
            // module and function expressions (sys_coverage.erl:479-486).
            let m = Box::new(instrument_expr_every_line(
                *m,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
            )?);
            let fun = Box::new(instrument_expr_every_line(
                *fun,
                bump,
                module,
                function,
                arity,
                clause_index,
                site_counter,
            )?);
            Ok(Expr::Remote {
                module: m,
                function: fun,
                anno,
            })
        }
        // Literals, variables, record field accesses (`Expr#r.f`: OTP's
        // `munge_expr` does not descend the access base), `#r.f` record
        // indexes, and `fun M:F/A` reference slots have no munged children
        // in `sys_coverage.erl` (they fall out of its final catch-all):
        // pass through.
        other => Ok(other),
    }
}

/// Instrument the key and value of every map entry for `EveryLine`
/// (`sys_coverage.erl`'s `map_field_assoc` / `map_field_exact` arms).
#[allow(clippy::too_many_arguments)]
fn instrument_map_entries_every_line(
    entries: Vec<MapEntry>,
    bump: &BumpCall,
    module: &Atom,
    function: &Atom,
    arity: u32,
    clause_index: u32,
    site_counter: &mut u32,
) -> Result<Vec<MapEntry>, RewriteError> {
    entries
        .into_iter()
        .map(|e| {
            Ok(MapEntry {
                key: instrument_expr_every_line(
                    e.key,
                    bump,
                    module,
                    function,
                    arity,
                    clause_index,
                    site_counter,
                )?,
                value: instrument_expr_every_line(
                    e.value,
                    bump,
                    module,
                    function,
                    arity,
                    clause_index,
                    site_counter,
                )?,
                kind: e.kind,
                anno: e.anno,
            })
        })
        .collect()
}

/// Instrument each clause body in `clauses` as an independent `EveryLine`
/// sequence (fresh `seen_lines` per clause).
fn instrument_clauses_every_line(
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
            let body = instrument_body_every_line(
                clause.body,
                bump,
                module,
                function,
                arity,
                idx as u32,
                site_counter,
                &mut HashSet::new(),
            )?;
            Ok(Clause {
                patterns: clause.patterns,
                guards: clause.guards,
                body,
                anno: clause.anno,
            })
        })
        .collect()
}

/// Instrument the expression-position children of each qualifier in `qualifiers`
/// for `EveryLine`.
///
/// - Generator source (`expr` on the right of `<-` / `<=` / map `<-`):
///   expression position; descend with [`instrument_expr_every_line`].
/// - Generator pattern (LHS): pattern position; do NOT descend.
/// - Filter `expr`: expression position; descend.
/// - Zip sub-qualifiers: recurse.
///
/// This mirrors `sys_coverage.erl::munge_qualifiers` (lines 640-673) which
/// calls `munge_expr` on every generator source and filter expression.
#[allow(clippy::too_many_arguments)]
fn instrument_qualifiers_every_line(
    qualifiers: Vec<Qualifier>,
    bump: &BumpCall,
    module: &Atom,
    function: &Atom,
    arity: u32,
    clause_index: u32,
    site_counter: &mut u32,
) -> Result<Vec<Qualifier>, RewriteError> {
    qualifiers
        .into_iter()
        .map(|q| match q {
            Qualifier::Generate {
                strict,
                pattern,
                expr,
                anno,
            } => Ok(Qualifier::Generate {
                strict,
                pattern,
                expr: Box::new(instrument_expr_every_line(
                    *expr,
                    bump,
                    module,
                    function,
                    arity,
                    clause_index,
                    site_counter,
                )?),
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
                expr: Box::new(instrument_expr_every_line(
                    *expr,
                    bump,
                    module,
                    function,
                    arity,
                    clause_index,
                    site_counter,
                )?),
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
                expr: Box::new(instrument_expr_every_line(
                    *expr,
                    bump,
                    module,
                    function,
                    arity,
                    clause_index,
                    site_counter,
                )?),
                anno,
            }),
            Qualifier::Zip { qualifiers, anno } => Ok(Qualifier::Zip {
                qualifiers: instrument_qualifiers_every_line(
                    qualifiers,
                    bump,
                    module,
                    function,
                    arity,
                    clause_index,
                    site_counter,
                )?,
                anno,
            }),
            Qualifier::Filter { expr, anno } => Ok(Qualifier::Filter {
                expr: Box::new(instrument_expr_every_line(
                    *expr,
                    bump,
                    module,
                    function,
                    arity,
                    clause_index,
                    site_counter,
                )?),
                anno,
            }),
        })
        .collect()
}

/// Wrap a comprehension head expression in a block so its own source line
/// receives a line bump, mirroring OTP's `?BLOCK1` wrapping in
/// `munge_comprehension` (sys_coverage.erl:624, macro at 66-72).
///
/// `?BLOCK1(Expr)` leaves an existing block untouched and otherwise wraps the
/// expression as `{block, erl_anno:new(0), [Expr]}`; the wrapped body is then
/// run through `munge_body`, which prepends a bump for the head's line and
/// recurses into nested body-bearing constructs. We do the same: feed a
/// single-element body through [`instrument_body_every_line`] (fresh
/// `seen_lines`), and re-use an existing block's body in place rather than
/// double-wrapping. The block carries line 0 (the macro's `erl_anno:new(0)`);
/// the bump line comes from the head expression itself, read inside
/// `instrument_body_every_line`.
#[allow(clippy::too_many_arguments)]
fn instrument_comprehension_head(
    head: Expr,
    bump: &BumpCall,
    module: &Atom,
    function: &Atom,
    arity: u32,
    clause_index: u32,
    site_counter: &mut u32,
) -> Result<Expr, RewriteError> {
    // `?BLOCK1`: an existing block is reused (its body munged); a non-block is
    // wrapped in a fresh block at line 0.
    let (body, anno) = match head {
        Expr::Block { body, anno } => (body, anno),
        other => (vec![other], Anno::new(0)),
    };
    let body = instrument_body_every_line(
        body,
        bump,
        module,
        function,
        arity,
        clause_index,
        site_counter,
        &mut HashSet::new(),
    )?;
    Ok(Expr::Block { body, anno })
}
