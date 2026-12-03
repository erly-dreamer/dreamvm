//! Form-patch instrumentation path.
//!
//! Flow per module:
//!
//! 1. RPC `code:get_object_code(Module)` -> `{Module, Binary, Filename}` or
//!    `error`. `Binary` is the object file found on the peer's code path;
//!    the companion keeps it to restore the module on uncover.
//! 2. Parse `Binary` via `erly-beam` -> `DebugInfo::Erlang { abstract_code, .. }`.
//!    Unwrap `{raw_abstract_v1, Forms}` wrapper when present (beam_lib compat shape).
//! 3. `erly_syntax::erl_ast::parse_forms(forms_term)` -> `Module`.
//! 4. Run `erly_syntax::erl_rewrite` `Instrument` pass with a `Custom` bump closure ->
//!    instrumented `Module`. The closure records a site->location table.
//! 5. `erly_syntax::erl_ast::print_module(&module)` -> Erlang source `String` (round-trips
//!    the instrumented AST back to source).
//! 6. RPC `erly_companion:cover_instrument(Module, Source, NumSites, Binary,
//!    Anchor)` -> `{ok, Owner}` | `{error, Reason}`. Under one peer-side lock
//!    the companion refuses a module another session owns or whose loaded
//!    code differs from `Binary` (uncover would otherwise end on different
//!    code), registers the owner's teardown with the anchor, and only then
//!    publishes the counter array and loads the instrumented code.
//!
//! Snapshot (`cover_read`):
//!   RPC `erly_companion:cover_read(Module, NumSites)` -> `{ok, [Count]}` (1-based).
//!   Map counts back via the site table to build `ModuleCoverage`.
//!
//! Reset (`cover_reset`):
//!   RPC `erly_companion:cover_reset(Module, Source, NumSites, Owner)` reloads
//!   the instrumented source with a fresh counter array. `counters` has no
//!   bulk-zero API; reloading the already-printed source is the cheapest
//!   correct choice.
//!
//! Uncover (`cover_uncover`):
//!   RPC `erly_companion:cover_uncover(Module, Owner)` -> `ok` | `{error, _}`.
//!   Best-effort on `Drop`. Reset and uncover act only for the session's
//!   owner, so they never touch another session's coverage.
//!
//! `Line` / `LineCounters` on FormPatch use `InstrumentSite::EveryLine` from
//! `erly_syntax::erl_rewrite`: one bump per unique source line per body sequence.
//! The site table records `ctx.line` per site; `map_line_snapshot` converts
//! the counter array to `LineCoverage` entries grouped under each function.

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use crate::deps::erly_beam_format::ParsedBeam;
use crate::deps::erly_erl_ast::{Anno, Expr, Module as ErlModule};
use crate::deps::erly_erl_rewrite::{
    BranchKind, BumpArgsTemplate, BumpCall, Instrument, InstrumentContext, InstrumentSite, Pass,
};
use crate::deps::erly_rpc::{PendingId, Rpc, take_badrpc_reason};
use erly_etf::{Term, into_binary, into_tuple};
use erly_symbols::{Atom, Pid, Ref};

use crate::cover::blocking::error::CoverClientError;
use crate::cover::blocking::types::{
    BranchCoverage, BranchLabel, ClauseCoverage, CoverPath, CoverageMode, CoverageSnapshot,
    FunctionCoverage, LineCoverage, ModuleCoverage,
};

// ---------------------------------------------------------------------------
// Per-module state retained for snapshot / reset / uncover
// ---------------------------------------------------------------------------

/// Per-site location info captured during instrumentation.
#[derive(Debug, Clone)]
pub(crate) struct SiteInfo {
    /// Global zero-based per-site index (matches the counters array index).
    pub index: u32,
    /// Function atom.
    pub function: Atom,
    /// Function arity.
    pub arity: u32,
    /// Zero-based clause index within the branch node (arm position).
    pub clause_index: u32,
    /// Source line of the clause.
    pub line: u32,
    /// Total number of arms in the branch node.
    pub arm_total: u32,
    /// Source line of the branch node (the `case`/`if`/... keyword).
    pub branch_node_line: u32,
    /// What kind of branch node this arm belongs to.
    pub branch_kind: Option<BranchKind>,
    /// Compiler-synthesized arm (e.g. Elixir `if`/`cond` else-arm).
    pub generated: bool,
}

/// The instrumented source and site table for one module, ready to load.
#[derive(Debug)]
pub(crate) struct InstrumentedModule {
    /// Instrumented Erlang source (for re-instrumentation on `reset`).
    pub source: String,
    /// Number of counter sites emitted.
    pub num_sites: u32,
    /// Site->location table; index `i` maps counter slot `i` to its source
    /// location.
    pub site_table: Vec<SiteInfo>,
}

/// Everything retained for one instrumented module on the form-patch path.
#[derive(Debug, Clone)]
pub(crate) struct FormPatchModuleState {
    /// Module atom.
    pub module: Atom,
    /// The reference the companion returned when this session started
    /// covering `module`. Reset and uncover act only for this owner; the
    /// companion keeps the original object code under it.
    pub owner: Ref,
    /// Instrumented Erlang source (for re-instrumentation on `reset`).
    pub source: String,
    /// Number of counter sites emitted.
    pub num_sites: u32,
    /// Site->location table; index `i` maps counter slot `i` to its source
    /// location.
    pub site_table: Vec<SiteInfo>,
}

// ---------------------------------------------------------------------------
// Internal RPC helpers (use the session's Rpc + Adapter indirectly)
// ---------------------------------------------------------------------------

fn a(s: &str) -> Atom {
    Atom::known(s)
}

/// Drive one pending RPC call to completion, returning the reply term.
pub(crate) fn drive_pending<A: crate::deps::erly_erldist::Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    timeout: Duration,
    context: &'static str,
) -> Result<Term, CoverClientError> {
    crate::deps::erly_rpc_blocking::drive(adapter, rpc, pending_id, timeout).map_err(|e| match e {
        // No reply term exists on these outcomes, so they map to the typed
        // missing-reply variants rather than the malformed-reply
        // `UnexpectedReply` (same mapping as the single-target and fleet
        // cover drivers).
        crate::deps::erly_rpc_blocking::DriveError::Timeout => {
            CoverClientError::Timeout { context }
        }
        crate::deps::erly_rpc_blocking::DriveError::NodeDown => {
            CoverClientError::NodeDown { context }
        }
        crate::deps::erly_rpc_blocking::DriveError::Adapter(e) => CoverClientError::Adapter {
            source: Box::new(e),
        },
    })
}

// ---------------------------------------------------------------------------
// Instrumentation pipeline (pure, no I/O)
// ---------------------------------------------------------------------------

/// Extract abstract forms from a decoded `Dbgi` payload.
///
/// Returns the form-list `Term` ready to pass to `erly_syntax::erl_ast::parse_forms`.
/// Handles the `{raw_abstract_v1, Forms}` wrapper that `beam_lib` historically
/// exposed: if `abstract_code` is a two-tuple `{raw_abstract_v1, Forms}`, unwrap
/// to `Forms`. This shape is not expected from `erly-beam` (it strips the
/// wrapper), but is handled for robustness.
///
/// Takes the already-decoded payload so the language router and the branch
/// share one `ParsedBeam::parse` + `Dbgi` decode per module.
fn abstract_forms_from_dbgi(
    module_atom: &Atom,
    dbgi: crate::deps::erly_beam_format::DebugInfo,
) -> Result<Term, CoverClientError> {
    let mut abstract_code = match dbgi {
        crate::deps::erly_beam_format::DebugInfo::Erlang { abstract_code, .. } => abstract_code,
        crate::deps::erly_beam_format::DebugInfo::Empty => {
            return Err(CoverClientError::InstrumentationFailed {
                module: module_atom.clone(),
                reason: "Dbgi chunk is empty (module compiled without debug_info)".to_owned(),
            });
        }
        crate::deps::erly_beam_format::DebugInfo::Elixir { .. } => {
            return Err(CoverClientError::InstrumentationFailed {
                module: module_atom.clone(),
                reason: "Elixir debug info format; Erlang abstract code required for form-patch"
                    .to_owned(),
            });
        }
        crate::deps::erly_beam_format::DebugInfo::Encrypted { .. } => {
            return Err(CoverClientError::InstrumentationFailed {
                module: module_atom.clone(),
                reason: "Dbgi chunk is encrypted; cannot extract abstract code".to_owned(),
            });
        }
        crate::deps::erly_beam_format::DebugInfo::Other { backend, .. } => {
            return Err(CoverClientError::InstrumentationFailed {
                module: module_atom.clone(),
                reason: format!(
                    "unknown debug info backend `{}`; Erlang abstract code required",
                    backend.as_str()
                ),
            });
        }
    };

    // Handle {raw_abstract_v1, Forms} wrapper (beam_lib compat shape).
    // erly-beam delivers the raw abstract_code term; the parser
    // unwraps the `{debug_info_v1, erl_abstract_code, {AbstrCode, Opts}}`
    // envelope and hands us `AbstrCode` which should be a form list. If
    // it's wrapped as `{raw_abstract_v1, Forms}` (legacy beam_lib path),
    // unwrap it.
    //
    // `Forms` is the module's entire abstract syntax tree, so the unwrap
    // pops it out of the tuple rather than cloning it. The shape check runs
    // on a shared borrow first: the non-wrapper path hands the whole term
    // back, so the `&mut` cannot span the decision.
    let wrapped = matches!(&abstract_code, Term::Tuple(elems)
        if elems.len() == 2
            && matches!(&elems[0], Term::Atom(a) if a.as_str() == "raw_abstract_v1"));
    let forms = if wrapped {
        let Term::Tuple(elems) = &mut abstract_code else {
            unreachable!("checked as a tuple above");
        };
        elems.pop().expect("checked as arity 2")
    } else {
        abstract_code
    };

    Ok(forms)
}

/// Shared reference to the per-module site table populated by the instrument pass.
type SiteTableRef = Arc<Mutex<Vec<SiteInfo>>>;

/// Build an `Instrument` pass + a site table for the given module and mode.
///
/// Returns `(pass, site_table_ref)` where `site_table_ref` is populated after
/// calling `pass.run(module)`.
pub(crate) fn build_instrument_pass(
    mode: CoverageMode,
    module_name: Atom,
) -> Result<(Instrument, SiteTableRef), CoverClientError> {
    let site_table: Arc<Mutex<Vec<SiteInfo>>> = Arc::new(Mutex::new(Vec::new()));
    let site_table_clone = Arc::clone(&site_table);
    let module_atom = module_name.clone();

    let bump_call = BumpCall {
        module: a("counters"),
        function: a("add"),
        args_template: BumpArgsTemplate::Custom(Arc::new(move |ctx: &InstrumentContext| {
            // Record the site.
            let info = SiteInfo {
                index: ctx.index,
                function: ctx.function.clone(),
                arity: ctx.arity,
                clause_index: ctx.clause_index,
                line: ctx.line,
                arm_total: ctx.arm_total,
                branch_node_line: ctx.branch_node_line,
                branch_kind: ctx.branch_kind,
                generated: ctx.generated,
            };
            site_table_clone.lock().unwrap().push(info);

            // Emit: counters:add(persistent_term:get({cover, Module}), Index+1, 1)
            let anno = Anno::new(ctx.line);
            vec![
                // persistent_term:get({cover, Module})
                Expr::Call {
                    callee: Box::new(Expr::Remote {
                        module: Box::new(Expr::Atom {
                            value: a("persistent_term"),
                            anno: anno.clone(),
                        }),
                        function: Box::new(Expr::Atom {
                            value: a("get"),
                            anno: anno.clone(),
                        }),
                        anno: anno.clone(),
                    }),
                    args: vec![Expr::Tuple {
                        elements: vec![
                            Expr::Atom {
                                value: a("cover"),
                                anno: anno.clone(),
                            },
                            Expr::Atom {
                                value: module_atom.clone(),
                                anno: anno.clone(),
                            },
                        ],
                        anno: anno.clone(),
                    }],
                    anno: anno.clone(),
                },
                // Index+1 (counters are 1-based)
                Expr::Integer {
                    value: (ctx.index as i64) + 1,
                    anno: anno.clone(),
                },
                // 1
                Expr::Integer {
                    value: 1,
                    anno: anno.clone(),
                },
            ]
        })),
    };

    let sites = match mode {
        CoverageMode::Function | CoverageMode::FunctionCounters => {
            vec![InstrumentSite::EveryClauseBody]
        }
        CoverageMode::Branch => {
            vec![InstrumentSite::EveryBranch]
        }
        CoverageMode::Line | CoverageMode::LineCounters => {
            vec![InstrumentSite::EveryLine]
        }
    };

    let pass = Instrument { bump_call, sites };
    Ok((pass, site_table))
}

/// Run the instrumentation pipeline for one Erlang-origin module.
///
/// Pure (no I/O): takes the module's decoded `Dbgi` payload (shared with the
/// language router so the container is parsed once per module), does the
/// rewrite, and returns the printed source with its site table.
pub(crate) fn instrument_module(
    module_atom: Atom,
    dbgi: crate::deps::erly_beam_format::DebugInfo,
    mode: CoverageMode,
) -> Result<InstrumentedModule, CoverClientError> {
    // Step 2: extract abstract forms from the decoded Dbgi payload.
    let forms_term = abstract_forms_from_dbgi(&module_atom, dbgi)?;
    // Steps 3-5: parse, instrument, print.
    rewrite_forms(module_atom, forms_term, mode)
}

/// Parse a module's abstract forms, run the Instrument pass, and print the
/// result as Erlang source.
///
/// The reader, the pass, and the printer recurse once per nesting level, so
/// this runs on its own thread with the stack `erly-syntax` documents for
/// them instead of on the caller's thread, whose stack may be smaller.
fn rewrite_forms(
    module_atom: Atom,
    forms_term: Term,
    mode: CoverageMode,
) -> Result<InstrumentedModule, CoverClientError> {
    std::thread::scope(|scope| {
        let worker = std::thread::Builder::new()
            .name("cover-form-patch".to_owned())
            .stack_size(crate::deps::READER_STACK_SIZE)
            .spawn_scoped(scope, || {
                rewrite_forms_here(module_atom.clone(), forms_term, mode)
            })
            .map_err(|e| CoverClientError::InstrumentationFailed {
                module: module_atom.clone(),
                reason: format!("spawning the form-patch thread: {e}"),
            })?;
        worker
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

fn rewrite_forms_here(
    module_atom: Atom,
    forms_term: Term,
    mode: CoverageMode,
) -> Result<InstrumentedModule, CoverClientError> {
    let erl_module: ErlModule =
        crate::deps::erly_erl_ast::parse_forms(forms_term).map_err(|e| {
            CoverClientError::InstrumentationFailed {
                module: module_atom.clone(),
                reason: format!("parse_forms error: {e:?}"),
            }
        })?;

    let (pass, site_table_ref) = build_instrument_pass(mode, module_atom.clone())?;
    let instrumented =
        pass.run(erl_module)
            .map_err(|e| CoverClientError::InstrumentationFailed {
                module: module_atom.clone(),
                reason: format!("Instrument pass error: {e:?}"),
            })?;

    // Drop `pass` before extracting the site table. `Instrument::run` takes
    // `&self`, so `pass` still holds a strong reference to the Arc inside the
    // closure. Dropping it first ensures try_unwrap sees only one owner.
    drop(pass);

    let site_table = Arc::try_unwrap(site_table_ref)
        .map_err(|_| CoverClientError::InstrumentationFailed {
            module: module_atom.clone(),
            reason: "site table Arc unexpectedly shared after pass".to_owned(),
        })?
        .into_inner()
        .expect("Mutex not poisoned");

    let num_sites = site_table.len() as u32;
    let source = crate::deps::erly_erl_ast::print_module(&instrumented);

    Ok(InstrumentedModule {
        source,
        num_sites,
        site_table,
    })
}

// ---------------------------------------------------------------------------
// Snapshot mapping (pure)
// ---------------------------------------------------------------------------

/// Map a `cover_read` count list to a `ModuleCoverage`.
///
/// `counts` is 1-based (index 1 = counter slot 1). `site_table` maps
/// zero-based site indices to source locations.
pub(crate) fn map_snapshot(
    module_atom: Atom,
    counts: &[u64],
    site_table: &[SiteInfo],
    mode: CoverageMode,
) -> ModuleCoverage {
    match mode {
        CoverageMode::Function | CoverageMode::FunctionCounters => {
            map_function_snapshot(module_atom, counts, site_table, mode)
        }
        CoverageMode::Branch => map_branch_snapshot(module_atom, counts, site_table),
        CoverageMode::Line | CoverageMode::LineCounters => {
            map_line_snapshot(module_atom, counts, site_table, mode)
        }
    }
}

fn map_function_snapshot(
    module_atom: Atom,
    counts: &[u64],
    site_table: &[SiteInfo],
    mode: CoverageMode,
) -> ModuleCoverage {
    use std::collections::BTreeMap;

    // Group SiteInfos by (function, arity) in emission order. Using BTreeMap
    // keeps function order deterministic.
    let mut groups: BTreeMap<(Atom, u32), Vec<&SiteInfo>> = BTreeMap::new();
    for info in site_table {
        groups
            .entry((info.function.clone(), info.arity))
            .or_default()
            .push(info);
    }

    let functions = groups
        .into_values()
        .map(|sites| {
            let first = sites[0];
            let clauses = sites
                .iter()
                .map(|site| {
                    // counter slots are 1-based: slot = site.index + 1
                    let count = counts.get(site.index as usize).copied().unwrap_or(0);
                    ClauseCoverage {
                        clause_index: site.clause_index,
                        hit: count > 0,
                        call_count: if matches!(mode, CoverageMode::FunctionCounters) {
                            Some(count)
                        } else {
                            None
                        },
                    }
                })
                .collect();
            FunctionCoverage {
                function: first.function.clone(),
                arity: first.arity,
                hit: None,
                call_count: None,
                clauses,
                line_coverage: vec![],
                branch_coverage: vec![],
            }
        })
        .collect();

    ModuleCoverage {
        module: module_atom,
        // The form-patch state carries the printed (instrumented) source, not
        // the original .erl path. Surfacing it as `file` would be misleading.
        // A higher-layer cover-report renderer synthesises `<module>.erl` when
        // `file` is `None`, which matches the common convention. A caller
        // that needs the actual source path threads it in from outside the
        // cover-live session.
        file: None,
        functions,
    }
}

fn map_branch_snapshot(
    module_atom: Atom,
    counts: &[u64],
    site_table: &[SiteInfo],
) -> ModuleCoverage {
    use std::collections::BTreeMap;

    // Group by (function, arity) for the FunctionCoverage wrapper.
    // Each SiteInfo carries the full per-arm context from the InstrumentContext:
    // clause_index (0-based arm position within the branch node), arm_total,
    // branch_node_line (source line of the case/if/... keyword), branch_kind,
    // and generated. Branch mode populates `branch_coverage` only -- `clauses`
    // (function-clause coverage) and `line_coverage` stay empty, the same way
    // `line_coverage` is left empty here and `branch_coverage` is left empty in
    // the function/line snapshots. Per-arm data lives in `branch_coverage`;
    // emitting a ClauseCoverage per arm would give a function with two branch
    // nodes duplicate clause indices (`[0, 1, 0, 1]`), which misrepresents the
    // function-clause roster ClauseCoverage is meant to be.
    let mut groups: BTreeMap<(Atom, u32), Vec<&SiteInfo>> = BTreeMap::new();
    for info in site_table {
        groups
            .entry((info.function.clone(), info.arity))
            .or_default()
            .push(info);
    }

    let functions = groups
        .into_values()
        .map(|sites| {
            let first = sites[0];
            let mut branch_coverage = vec![];

            for site in &sites {
                let count = counts.get(site.index as usize).copied().unwrap_or(0);
                // branch_kind is always Some in EveryBranch (branch) mode; every
                // site is a branch arm. Unwrapping here is correct: a None would
                // mean the rewriter emitted a branch site without classifying it,
                // which is an invariant violation.
                let branch_kind = site
                    .branch_kind
                    .expect("branch site has no branch_kind; InstrumentContext invariant violated");
                branch_coverage.push(BranchCoverage {
                    node_line: site.branch_node_line,
                    label: BranchLabel::Clause {
                        index: site.clause_index,
                        total: site.arm_total,
                    },
                    branch_kind,
                    generated: site.generated,
                    hit: count > 0,
                    // Form-patch instrumentation always uses counters:add, so
                    // the raw count is always available on this path.
                    call_count: Some(count),
                });
            }

            FunctionCoverage {
                function: first.function.clone(),
                arity: first.arity,
                hit: None,
                call_count: None,
                clauses: vec![],
                line_coverage: vec![],
                branch_coverage,
            }
        })
        .collect();

    ModuleCoverage {
        module: module_atom,
        // The form-patch state carries the printed (instrumented) source, not
        // the original .erl path. Surfacing it as `file` would be misleading.
        // A higher-layer cover-report renderer synthesises `<module>.erl` when
        // `file` is `None`, which matches the common convention. A caller
        // that needs the actual source path threads it in from outside the
        // cover-live session.
        file: None,
        functions,
    }
}

fn map_line_snapshot(
    module_atom: Atom,
    counts: &[u64],
    site_table: &[SiteInfo],
    mode: CoverageMode,
) -> ModuleCoverage {
    use std::collections::BTreeMap;

    // Group EveryLine sites by (function, arity).  Within each group, each
    // site represents one unique source line (deduped by the EveryLine pass).
    // Multiple sites can share the same line number when the line appears in
    // more than one body sequence (e.g. a line inside a case clause AND the
    // surrounding function clause body); we merge them by summing counts.
    let mut groups: BTreeMap<(Atom, u32), Vec<&SiteInfo>> = BTreeMap::new();
    for info in site_table {
        groups
            .entry((info.function.clone(), info.arity))
            .or_default()
            .push(info);
    }

    let functions = groups
        .into_values()
        .map(|sites| {
            let first = sites[0];

            // Aggregate counts per line number (sum across all sites for the
            // same line so overlapping body sequences don't double-count hits
            // in the boolean sense).
            let mut line_totals: BTreeMap<u32, u64> = BTreeMap::new();
            for site in &sites {
                let count = counts.get(site.index as usize).copied().unwrap_or(0);
                let total = line_totals.entry(site.line).or_insert(0);
                *total = total.saturating_add(count);
            }

            let line_coverage = line_totals
                .into_iter()
                .map(|(line, total)| LineCoverage {
                    line,
                    hit: total > 0,
                    call_count: if matches!(mode, CoverageMode::LineCounters) {
                        Some(total)
                    } else {
                        None
                    },
                })
                .collect();

            FunctionCoverage {
                function: first.function.clone(),
                arity: first.arity,
                hit: None,
                call_count: None,
                clauses: vec![],
                line_coverage,
                branch_coverage: vec![],
            }
        })
        .collect();

    ModuleCoverage {
        module: module_atom,
        // The form-patch state carries the printed (instrumented) source, not
        // the original .erl path. Surfacing it as `file` would be misleading.
        // A higher-layer cover-report renderer synthesises `<module>.erl` when
        // `file` is `None`, which matches the common convention. A caller
        // that needs the actual source path threads it in from outside the
        // cover-live session.
        file: None,
        functions,
    }
}

// ---------------------------------------------------------------------------
// RPC helpers for companion cover_* calls
// ---------------------------------------------------------------------------

/// `code:get_object_code(Module)` -> `(Binary, Filename)` or error.
pub(crate) fn rpc_get_object_code<A: crate::deps::erly_erldist::Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    module: &Atom,
    timeout: Duration,
) -> Result<Vec<u8>, CoverClientError> {
    let args = Term::List {
        elements: vec![Term::Atom(module.clone())],
        tail: Box::new(Term::Nil),
    };
    let (pending_id, msg) = rpc.call(a("code"), a("get_object_code"), args);
    if let Err(e) = adapter.send(msg) {
        // `Rpc::call` already inserted the pending entry; a rejected send
        // would leave it awaiting in the caller-owned `Rpc`. Cancel so the
        // correlation is retired before the error surfaces.
        rpc.cancel(pending_id);
        return Err(CoverClientError::Adapter {
            source: Box::new(e),
        });
    }
    let mut reply = drive_pending(adapter, rpc, pending_id, timeout, "code:get_object_code/1")?;
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(CoverClientError::BadRpc {
            call: "code:get_object_code/1",
            reason: Box::new(reason),
        });
    }
    // Expected: {Module, Binary, Filename} (3-tuple), or the atom `error`.
    if matches!(&reply, Term::Atom(a) if a.as_str() == "error") {
        return Err(CoverClientError::InstrumentationFailed {
            module: module.clone(),
            reason: "code:get_object_code/1 returned error (module not loaded or no beam on disk)"
                .to_owned(),
        });
    }
    let mut elems = into_tuple(reply, 3).map_err(|term| CoverClientError::UnexpectedReply {
        context: "code:get_object_code/1",
        term,
    })?;
    // {Module, Binary, Filename}: the filename is unused here.
    elems.pop();
    let binary = elems.pop().expect("checked as arity 3");
    let reply_module = elems.pop().expect("checked as arity 3");
    if !matches!(&reply_module, Term::Atom(m) if m == module) {
        return Err(CoverClientError::UnexpectedReply {
            context: "code:get_object_code/1 module field",
            term: erly_etf::describe_term(&reply_module),
        });
    }
    // A whole compiled BEAM module -- move the buffer, do not copy it.
    into_binary(binary).map_err(|term| CoverClientError::UnexpectedReply {
        context: "code:get_object_code/1 binary field",
        term,
    })
}

/// Call `erly_companion:Function(Args)` and return its reply, mapping a
/// `{badrpc, _}` envelope to [`CoverClientError::BadRpc`].
fn companion_call<A: crate::deps::erly_erldist::Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    function: &str,
    args: Vec<Term>,
    context: &'static str,
    timeout: Duration,
) -> Result<Term, CoverClientError> {
    let args = Term::List {
        elements: args,
        tail: Box::new(Term::Nil),
    };
    let (pending_id, msg) = rpc.call(a("erly_companion"), a(function), args);
    if let Err(e) = adapter.send(msg) {
        // `Rpc::call` already inserted the pending entry; a rejected send
        // would leave it awaiting in the caller-owned `Rpc`. Cancel so the
        // correlation is retired before the error surfaces.
        rpc.cancel(pending_id);
        return Err(CoverClientError::Adapter {
            source: Box::new(e),
        });
    }
    let mut reply = drive_pending(adapter, rpc, pending_id, timeout, context)?;
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(CoverClientError::BadRpc {
            call: context,
            reason: Box::new(reason),
        });
    }
    Ok(reply)
}

/// The reason of an `{error, Reason}` reply.
fn error_reason(reply: &Term) -> Option<&Term> {
    match reply {
        Term::Tuple(elems)
            if elems.len() == 2 && matches!(&elems[0], Term::Atom(e) if e.as_str() == "error") =>
        {
            Some(&elems[1])
        }
        _ => None,
    }
}

/// `erly_companion:cover_instrument(Module, Source, NumSites, OriginalBin,
/// Anchor)` -> `{ok, Owner}` | `{error, Reason}`.
///
/// The companion checks ownership, compares the loaded code with
/// `original_beam`, registers the owner's teardown with `anchor`, and
/// publishes, all under one lock. Every `{error, _}` reply means nothing was
/// published.
pub(crate) fn rpc_cover_instrument<A: crate::deps::erly_erldist::Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    module: &Atom,
    instrumented: &InstrumentedModule,
    original_beam: &[u8],
    anchor: Option<&Pid>,
    timeout: Duration,
) -> Result<Ref, CoverClientError> {
    const CONTEXT: &str = "erly_companion:cover_instrument/5";
    let reply = companion_call(
        rpc,
        adapter,
        "cover_instrument",
        vec![
            Term::Atom(module.clone()),
            Term::Binary(instrumented.source.as_bytes().to_vec()),
            Term::Integer(instrumented.num_sites as i32),
            Term::Binary(original_beam.to_vec()),
            anchor.map_or_else(|| Term::Atom(a("undefined")), |pid| Term::Pid(pid.clone())),
        ],
        CONTEXT,
        timeout,
    )?;
    if let Term::Tuple(elems) = &reply
        && let [Term::Atom(ok), Term::Reference(owner)] = elems.as_slice()
        && ok.as_str() == "ok"
    {
        return Ok(owner.clone());
    }
    match error_reason(&reply) {
        Some(Term::Atom(reason)) if reason.as_str() == "already_covered" => {
            Err(CoverClientError::AlreadyCovered {
                module: module.clone(),
            })
        }
        Some(Term::Atom(reason)) if reason.as_str() == "loaded_code_differs" => {
            Err(CoverClientError::LoadedCodeDiffers {
                module: module.clone(),
            })
        }
        Some(reason) => Err(CoverClientError::InstrumentationFailed {
            module: module.clone(),
            reason: format!("{CONTEXT} error: {:?}", erly_etf::describe_term(reason)),
        }),
        None => Err(CoverClientError::UnexpectedReply {
            context: CONTEXT,
            term: erly_etf::describe_term(&reply),
        }),
    }
}

/// `erly_companion:cover_reset(Module, Source, NumSites, Owner)` -> `ok` |
/// `{error, Reason}`: reload this owner's module with a fresh counter array.
fn rpc_cover_reset<A: crate::deps::erly_erldist::Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    state: &FormPatchModuleState,
    timeout: Duration,
) -> Result<(), CoverClientError> {
    const CONTEXT: &str = "erly_companion:cover_reset/4";
    let reply = companion_call(
        rpc,
        adapter,
        "cover_reset",
        vec![
            Term::Atom(state.module.clone()),
            Term::Binary(state.source.as_bytes().to_vec()),
            Term::Integer(state.num_sites as i32),
            Term::Reference(state.owner.clone()),
        ],
        CONTEXT,
        timeout,
    )?;
    match (&reply, error_reason(&reply)) {
        (Term::Atom(ok), _) if ok.as_str() == "ok" => Ok(()),
        (_, Some(reason)) => Err(CoverClientError::InstrumentationFailed {
            module: state.module.clone(),
            reason: format!("{CONTEXT} error: {:?}", erly_etf::describe_term(reason)),
        }),
        _ => Err(CoverClientError::UnexpectedReply {
            context: CONTEXT,
            term: erly_etf::describe_term(&reply),
        }),
    }
}

/// `erly_companion:cover_read(Module, NumSites)` -> `[Count]` (0-based slice,
/// 1-based on the wire -> converted to 0-based for `map_snapshot`).
///
/// Returns a `Vec<u64>` of length `num_sites`; index `i` = counter slot `i+1`.
pub(crate) fn rpc_cover_read<A: crate::deps::erly_erldist::Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    module: &Atom,
    num_sites: u32,
    timeout: Duration,
) -> Result<Vec<u64>, CoverClientError> {
    let args = Term::List {
        elements: vec![Term::Atom(module.clone()), Term::Integer(num_sites as i32)],
        tail: Box::new(Term::Nil),
    };
    let (pending_id, msg) = rpc.call(a("erly_companion"), a("cover_read"), args);
    if let Err(e) = adapter.send(msg) {
        // `Rpc::call` already inserted the pending entry; a rejected send
        // would leave it awaiting in the caller-owned `Rpc`. Cancel so the
        // correlation is retired before the error surfaces.
        rpc.cancel(pending_id);
        return Err(CoverClientError::Adapter {
            source: Box::new(e),
        });
    }
    let mut reply = drive_pending(
        adapter,
        rpc,
        pending_id,
        timeout,
        "erly_companion:cover_read/2",
    )?;
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(CoverClientError::BadRpc {
            call: "erly_companion:cover_read/2",
            reason: Box::new(reason),
        });
    }
    let mut elems = into_tuple(reply, 2)
        .map_err(|term| CoverClientError::UnexpectedReply {
            context: "erly_companion:cover_read/2",
            term,
        })?
        .into_iter();
    let status = elems.next().expect("two-element tuple has a status");
    let payload = elems.next().expect("two-element tuple has a payload");

    match &status {
        Term::Atom(ok) if ok.as_str() == "ok" => parse_count_list(payload, num_sites, module),
        Term::Atom(err) if err.as_str() == "error" => match &payload {
            Term::Atom(reason) if reason.as_str() == "not_instrumented" => {
                Err(CoverClientError::NotCovered {
                    module: module.clone(),
                })
            }
            reason => Err(CoverClientError::UnexpectedReply {
                context: "erly_companion:cover_read/2 error",
                term: erly_etf::describe_term(reason),
            }),
        },
        // Describes the status field rather than the enclosing tuple: the
        // arity is already known from `into_tuple`, so `tuple/2` would say
        // nothing, and the sibling error arm above describes its field too.
        _ => Err(CoverClientError::UnexpectedReply {
            context: "erly_companion:cover_read/2",
            term: erly_etf::describe_term(&status),
        }),
    }
}

fn parse_count_list(
    list: Term,
    num_sites: u32,
    module: &Atom,
) -> Result<Vec<u64>, CoverClientError> {
    let list_shape = erly_etf::describe_term(&list);
    let mut list = list;
    let elems = match &mut list {
        Term::Nil => vec![],
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            std::mem::take(elements)
        }
        _ => {
            return Err(CoverClientError::UnexpectedReply {
                context: "erly_companion:cover_read/2 count list",
                term: list_shape,
            });
        }
    };

    // The companion sends exactly max(num_sites, 1) counters: a module
    // without sites still gets a one-slot array.
    let expected = num_sites.max(1) as usize;
    if elems.len() != expected {
        return Err(CoverClientError::InstrumentationFailed {
            module: module.clone(),
            reason: format!(
                "cover_read returned {} counts, expected {}",
                elems.len(),
                expected
            ),
        });
    }

    let mut counts = Vec::with_capacity(num_sites as usize);
    for elem in elems.into_iter().take(num_sites as usize) {
        // A busy counter outgrows the 32-bit ETF integer and arrives as a
        // big integer.
        let n = erly_etf::expect_nonneg_integer(&elem).map_err(|term| {
            CoverClientError::UnexpectedReply {
                context: "erly_companion:cover_read/2 count element",
                term,
            }
        })?;
        counts.push(n);
    }
    Ok(counts)
}

/// `erly_companion:cover_uncover(Module, Owner)` -> `ok` | `{error, _}`:
/// reload the object code captured at start and erase the bindings, only
/// for this owner.
pub(crate) fn rpc_cover_uncover<A: crate::deps::erly_erldist::Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    state: &FormPatchModuleState,
    timeout: Duration,
) -> Result<(), CoverClientError> {
    const CONTEXT: &str = "erly_companion:cover_uncover/2";
    let reply = companion_call(
        rpc,
        adapter,
        "cover_uncover",
        uncover_args(state),
        CONTEXT,
        timeout,
    )?;
    match &reply {
        Term::Atom(ok) if ok.as_str() == "ok" => Ok(()),
        _ => Err(CoverClientError::UnexpectedReply {
            context: CONTEXT,
            term: erly_etf::describe_term(&reply),
        }),
    }
}

fn uncover_args(state: &FormPatchModuleState) -> Vec<Term> {
    vec![
        Term::Atom(state.module.clone()),
        Term::Reference(state.owner.clone()),
    ]
}

// ---------------------------------------------------------------------------
// Elixir backend: peer-side debug_info conversion
// ---------------------------------------------------------------------------

/// RPC `elixir_erl:debug_info(erlang_v1, Module, Data, [])` on the peer.
///
/// `Data` is the `{elixir_v1, MetadataMap, Specs}` tuple extracted from the
/// Dbgi chunk by `erly-beam`. The peer must have `elixir_erl` on its
/// code path (i.e. the `elixir` OTP application is loaded). Returns the
/// Erlang abstract forms term on success.
///
/// Error mapping:
/// - `{ok, Forms}` -> `Ok(Forms)`.
/// - `{error, Reason}` | `{:error, Reason}` -> `InstrumentationFailed`.
/// - `{badrpc, {'EXIT', {undef, _}}}` -> `InstrumentationFailed` with
///   "elixir_erl backend not available on peer".
/// - Other shapes -> `UnexpectedReply`.
pub(crate) fn rpc_elixir_debug_info<A: crate::deps::erly_erldist::Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    module: &Atom,
    elixir_data: Term,
    timeout: Duration,
) -> Result<Term, CoverClientError> {
    // elixir_erl:debug_info(erlang_v1, Module, Data, [])
    let args = Term::List {
        elements: vec![
            Term::Atom(a("erlang_v1")),
            Term::Atom(module.clone()),
            elixir_data,
            Term::Nil,
        ],
        tail: Box::new(Term::Nil),
    };
    let (pending_id, msg) = rpc.call(a("elixir_erl"), a("debug_info"), args);
    if let Err(e) = adapter.send(msg) {
        // `Rpc::call` already inserted the pending entry; a rejected send
        // would leave it awaiting in the caller-owned `Rpc`. Cancel so the
        // correlation is retired before the error surfaces.
        rpc.cancel(pending_id);
        return Err(CoverClientError::Adapter {
            source: Box::new(e),
        });
    }
    let mut reply = drive_pending(adapter, rpc, pending_id, timeout, "elixir_erl:debug_info/4")?;
    // Handle {badrpc, Reason} before pattern-matching the success shape.
    // The {badrpc, {'EXIT', {undef, _}}} case gets a specific error message
    // (elixir_erl not loaded); all other badrpc shapes surface as the
    // top-level BadRpc variant so the reason term is preserved.
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        let is_undef = matches!(&reason, Term::Tuple(exit_elems)
            if exit_elems.len() == 2
                && matches!(&exit_elems[0], Term::Atom(a) if a.as_str() == "EXIT")
                && matches!(&exit_elems[1], Term::Tuple(inner)
                    if !inner.is_empty()
                        && matches!(&inner[0], Term::Atom(a) if a.as_str() == "undef")));
        return if is_undef {
            Err(CoverClientError::InstrumentationFailed {
                module: module.clone(),
                reason: "elixir_erl backend not available on peer (not an Elixir node?)".to_owned(),
            })
        } else {
            Err(CoverClientError::BadRpc {
                call: "elixir_erl:debug_info/4",
                reason: Box::new(reason),
            })
        };
    }

    let mut elems = into_tuple(reply, 2).map_err(|term| CoverClientError::UnexpectedReply {
        context: "elixir_erl:debug_info/4",
        term,
    })?;
    // {ok, Forms} | {error, Reason}: pop the value field first so the ok
    // arm can move the forms tree out instead of cloning it.
    let value = elems.pop().expect("checked as arity 2");
    let tag = elems.pop().expect("checked as arity 2");
    match (&tag, &value) {
        (Term::Atom(ok), _) if ok.as_str() == "ok" => Ok(value),
        (Term::Atom(err), _) if err.as_str() == "error" => {
            Err(CoverClientError::InstrumentationFailed {
                module: module.clone(),
                reason: format!(
                    "elixir_erl:debug_info/4 error: {:?}",
                    erly_etf::describe_term(&value)
                ),
            })
        }
        _ => Err(CoverClientError::UnexpectedReply {
            context: "elixir_erl:debug_info/4",
            term: erly_etf::describe_term(&Term::Tuple(vec![tag, value])),
        }),
    }
}

/// Instrument an Elixir-origin module:
/// 1. Read `DebugInfo::Elixir { version, metadata, specs }` from the
///    already-decoded `Dbgi` payload (shared with the language router so
///    the container is parsed once per module).
/// 2. Reconstruct `Data = {version, metadata, specs}` tuple.
/// 3. RPC `elixir_erl:debug_info(erlang_v1, Module, Data, [])` -> Erlang forms.
/// 4. Follow the same `parse_forms` -> `Instrument` -> `print_module` pipeline
///    as the Erlang path.
pub(crate) fn instrument_module_elixir<A: crate::deps::erly_erldist::Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    module_atom: Atom,
    dbgi: crate::deps::erly_beam_format::DebugInfo,
    mode: CoverageMode,
    timeout: Duration,
) -> Result<InstrumentedModule, CoverClientError> {
    let (version, metadata, specs) = match dbgi {
        crate::deps::erly_beam_format::DebugInfo::Elixir {
            version,
            metadata,
            specs,
        } => (version, metadata, specs),
        crate::deps::erly_beam_format::DebugInfo::Erlang { .. } => {
            // Caller should have taken the Erlang path; be defensive.
            return Err(CoverClientError::InstrumentationFailed {
                module: module_atom.clone(),
                reason: "instrument_module_elixir called on Erlang Dbgi; use instrument_module"
                    .to_owned(),
            });
        }
        crate::deps::erly_beam_format::DebugInfo::Empty => {
            return Err(CoverClientError::InstrumentationFailed {
                module: module_atom.clone(),
                reason: "Dbgi chunk is empty (module compiled without debug_info)".to_owned(),
            });
        }
        crate::deps::erly_beam_format::DebugInfo::Encrypted { .. } => {
            return Err(CoverClientError::InstrumentationFailed {
                module: module_atom.clone(),
                reason: "Dbgi chunk is encrypted; cannot extract abstract code".to_owned(),
            });
        }
        crate::deps::erly_beam_format::DebugInfo::Other { backend, .. } => {
            return Err(CoverClientError::InstrumentationFailed {
                module: module_atom.clone(),
                reason: format!(
                    "unknown debug info backend `{}`; Erlang or Elixir abstract code required",
                    backend.as_str()
                ),
            });
        }
    };

    // Reconstruct Data = {elixir_v1, MetadataMap, Specs} for the backend call.
    let elixir_data = Term::Tuple(vec![Term::Atom(version), metadata, specs]);

    // Peer-side conversion: elixir_erl:debug_info(erlang_v1, Module, Data, []).
    let forms_term = rpc_elixir_debug_info(rpc, adapter, &module_atom, elixir_data, timeout)?;

    // Parse, instrument, and print, as on the Erlang path.
    rewrite_forms(module_atom, forms_term, mode)
}

// ---------------------------------------------------------------------------
// Session-level entry points (called from session.rs)
// ---------------------------------------------------------------------------

/// Instrument a list of modules on the peer using the form-patch path.
///
/// For each module:
///
/// 1. `code:get_object_code/1` to capture the original `.beam`.
/// 2. Parse and rewrite:
///    - Erlang modules: parse locally and rewrite via the Instrument pass.
///    - Elixir modules: RPC `elixir_erl:debug_info(erlang_v1, ...)` on the
///      peer to obtain Erlang forms, then follow the same Instrument pass.
/// 3. `erly_companion:cover_instrument/5` to claim, compile, and load on the
///    peer. With an `anchor`, the companion registers the module's teardown
///    with it before publishing.
///
/// Returns one `FormPatchModuleState` per successfully instrumented module.
///
/// On error, returns `Err((acknowledged, err))` where `acknowledged` holds
/// the modules instrumented before the failure; the caller uncovers them
/// with `fp_uncover_all`. A failing module whose start request went out
/// but whose outcome is unknown is never uncovered blindly. With an anchor,
/// the anchor holds its teardown if the start published. Without one, the
/// error is [`CoverClientError::InstrumentationUncertain`].
pub(crate) fn fp_instrument_modules<A: crate::deps::erly_erldist::Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    modules: &[Atom],
    mode: CoverageMode,
    anchor: Option<&Pid>,
    attempted_anchor_actions: &mut usize,
    timeout: Duration,
) -> Result<Vec<FormPatchModuleState>, (Vec<FormPatchModuleState>, CoverClientError)> {
    let mut states: Vec<FormPatchModuleState> = Vec::with_capacity(modules.len());
    for module in modules {
        match fp_instrument_module(
            rpc,
            adapter,
            module,
            mode,
            anchor,
            attempted_anchor_actions,
            timeout,
        ) {
            Ok(state) => states.push(state),
            Err(err) => return Err((states, err)),
        }
    }
    Ok(states)
}

/// Instrument one module for [`fp_instrument_modules`].
fn fp_instrument_module<A: crate::deps::erly_erldist::Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    module: &Atom,
    mode: CoverageMode,
    anchor: Option<&Pid>,
    attempted_anchor_actions: &mut usize,
    timeout: Duration,
) -> Result<FormPatchModuleState, CoverClientError> {
    let original_beam = rpc_get_object_code(rpc, adapter, module, timeout)?;

    // Parse the container and decode the Dbgi chunk once; the decoded
    // payload both routes language selection and feeds the selected branch.
    let failed = |reason: String| CoverClientError::InstrumentationFailed {
        module: module.clone(),
        reason,
    };
    let parsed =
        ParsedBeam::parse(&original_beam).map_err(|e| failed(format!("beam parse error: {e}")))?;
    let dbgi = parsed
        .dbgi()
        .ok_or_else(|| {
            failed("Dbgi chunk absent (compiled with +strip or no_debug_info)".to_owned())
        })?
        .map_err(|e| failed(format!("Dbgi decode error: {e}")))?;

    // Rewrite and print. Route to the Elixir path when the Dbgi chunk uses
    // the elixir_erl backend.
    let instrumented = if matches!(
        dbgi,
        crate::deps::erly_beam_format::DebugInfo::Elixir { .. }
    ) {
        instrument_module_elixir(rpc, adapter, module.clone(), dbgi, mode, timeout)?
    } else {
        instrument_module(module.clone(), dbgi, mode)?
    };

    if anchor.is_some() {
        *attempted_anchor_actions += 1;
    }
    match rpc_cover_instrument(
        rpc,
        adapter,
        module,
        &instrumented,
        &original_beam,
        anchor,
        timeout,
    ) {
        Ok(owner) => Ok(FormPatchModuleState {
            module: module.clone(),
            owner,
            source: instrumented.source,
            num_sites: instrumented.num_sites,
            site_table: instrumented.site_table,
        }),
        // The companion answered: nothing was published.
        Err(
            err @ (CoverClientError::InstrumentationFailed { .. }
            | CoverClientError::AlreadyCovered { .. }
            | CoverClientError::LoadedCodeDiffers { .. }),
        ) => Err(err),
        // The anchor holds the teardown the companion registered before
        // publishing, if it published.
        Err(err) if anchor.is_some() => Err(err),
        Err(err) => Err(CoverClientError::InstrumentationUncertain {
            module: module.clone(),
            source: Box::new(err),
        }),
    }
}

/// Snapshot all instrumented modules.
pub(crate) fn fp_snapshot<A: crate::deps::erly_erldist::Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    states: &[FormPatchModuleState],
    mode: CoverageMode,
    timeout: Duration,
) -> Result<CoverageSnapshot, CoverClientError> {
    let mut snap = CoverageSnapshot {
        modules: Vec::new(),
        mode,
        path_used: CoverPath::FormPatch,
        at: SystemTime::now(),
    };

    for state in states {
        let counts = rpc_cover_read(rpc, adapter, &state.module, state.num_sites, timeout)?;
        let mod_cov = map_snapshot(state.module.clone(), &counts, &state.site_table, mode);
        snap.modules.push(mod_cov);
    }

    Ok(snap)
}

/// Reset all instrumented modules by reloading them with fresh counter arrays.
///
/// Reloading the instrumented source is the simplest correct reset: `counters`
/// has no bulk-zero API, and re-using the same pre-printed source avoids
/// re-running the full AST pipeline. The companion re-creates the counter
/// array and reloads the module, so all counters start at zero.
pub(crate) fn fp_reset<A: crate::deps::erly_erldist::Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    states: &[FormPatchModuleState],
    timeout: Duration,
) -> Result<(), CoverClientError> {
    for state in states {
        rpc_cover_reset(rpc, adapter, state, timeout)?;
    }
    Ok(())
}

/// Uncover all instrumented modules (best-effort: continues even on error).
///
/// Returns the first error encountered, or `Ok(())` if all uncovered cleanly.
pub(crate) fn fp_uncover_all<A: crate::deps::erly_erldist::Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    states: &[FormPatchModuleState],
    timeout: Duration,
) -> Result<(), CoverClientError> {
    let mut first_err: Option<CoverClientError> = None;
    for state in states {
        if let Err(e) = rpc_cover_uncover(rpc, adapter, state, timeout)
            && first_err.is_none()
        {
            first_err = Some(e);
        }
    }
    match first_err {
        None => Ok(()),
        Some(e) => Err(e),
    }
}

/// Send `cover_uncover` fire-and-forget (no reply wait). Used in `Drop`.
pub(crate) fn fp_uncover_fire_and_forget<A: crate::deps::erly_erldist::Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    states: &[FormPatchModuleState],
) {
    for state in states {
        let args = Term::List {
            elements: uncover_args(state),
            tail: Box::new(Term::Nil),
        };
        let (pending_id, msg) = rpc.call(a("erly_companion"), a("cover_uncover"), args);
        let _ = adapter.send(msg);
        // Nobody polls this correlation: retire the registration so the
        // caller-owned `Rpc` holds no awaiting entry past the drop; the late
        // reply (if any) arrives for an unknown alias and is discarded.
        rpc.cancel(pending_id);
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use dreamvm_test_support::otp_harness::mock::MockAdapter;
    use erly_dist::Adapter as _;
    use erly_symbols::{Atom, Pid};

    use super::*;
    use crate::deps::erly_rpc::LocalCaller;

    fn test_rpc() -> Rpc {
        let caller = LocalCaller::try_from_raw(
            erly_symbols::NodeName::from_atom(Atom::known("erly@host")).expect("valid node name"),
            7,
        )
        .expect("nonzero literal");
        Rpc::new(caller, false)
    }

    // ---- drive_pending missing-reply classification ----

    /// A reply deadline with no reply is the typed `Timeout`, not a
    /// malformed-reply `UnexpectedReply`: no reply term exists to describe.
    #[test]
    fn no_reply_within_deadline_is_typed_timeout() {
        let mut rpc = test_rpc();
        let (mut adapter, _sent) = MockAdapter::new(vec![]);
        let (pending_id, msg) = rpc.call(
            Atom::known("erly_companion"),
            Atom::known("cover_instrument"),
            Term::Nil,
        );
        adapter.send(msg).expect("send");

        let err = drive_pending(
            &mut adapter,
            &mut rpc,
            pending_id,
            Duration::from_millis(50),
            "erly_companion:cover_instrument/5",
        )
        .expect_err("no reply must time out");
        assert!(
            matches!(&err, CoverClientError::Timeout { .. }),
            "got {err:?}"
        );
    }

    /// A channel close before the reply is the typed `NodeDown`, not a
    /// malformed-reply `UnexpectedReply`.
    #[test]
    fn closed_channel_is_typed_node_down() {
        let mut rpc = test_rpc();
        let (mut adapter, _sent) = MockAdapter::dropping_after_send();
        let (pending_id, msg) = rpc.call(
            Atom::known("erly_companion"),
            Atom::known("cover_instrument"),
            Term::Nil,
        );
        adapter.send(msg).expect("send");

        let err = drive_pending(
            &mut adapter,
            &mut rpc,
            pending_id,
            Duration::from_secs(2),
            "erly_companion:cover_instrument/5",
        )
        .expect_err("closed channel must surface NodeDown");
        assert!(
            matches!(&err, CoverClientError::NodeDown { .. }),
            "got {err:?}"
        );
    }

    // Build a minimal site table for testing snapshot mapping (function/line modes).
    // branch_kind is None; use make_branch_sites for branch-mode tests.
    fn make_sites(entries: &[(&str, u32, u32, u32)]) -> Vec<SiteInfo> {
        entries
            .iter()
            .enumerate()
            .map(|(i, (func, arity, clause_idx, line))| SiteInfo {
                index: i as u32,
                function: Atom::known(func),
                arity: *arity,
                clause_index: *clause_idx,
                line: *line,
                arm_total: 0,
                branch_node_line: *line,
                branch_kind: None,
                generated: false,
            })
            .collect()
    }

    // Build a site table for branch-mode snapshot tests.
    // entries: (func, arity, clause_index, line, arm_total, branch_node_line, branch_kind)
    fn make_branch_sites(entries: &[(&str, u32, u32, u32, u32, u32, BranchKind)]) -> Vec<SiteInfo> {
        entries
            .iter()
            .enumerate()
            .map(
                |(i, (func, arity, clause_idx, line, arm_total, branch_node_line, kind))| {
                    SiteInfo {
                        index: i as u32,
                        function: Atom::known(func),
                        arity: *arity,
                        clause_index: *clause_idx,
                        line: *line,
                        arm_total: *arm_total,
                        branch_node_line: *branch_node_line,
                        branch_kind: Some(*kind),
                        generated: false,
                    }
                },
            )
            .collect()
    }

    #[test]
    fn parse_count_list_consumes_proper_list() {
        let counts = parse_count_list(
            Term::List {
                elements: vec![Term::SmallInteger(3), Term::Integer(5)],
                tail: Box::new(Term::Nil),
            },
            2,
            &Atom::known("m"),
        )
        .unwrap();

        assert_eq!(counts, vec![3, 5]);
    }

    #[test]
    fn parse_count_list_rejects_improper_list() {
        let error = parse_count_list(
            Term::List {
                elements: vec![Term::SmallInteger(3)],
                tail: Box::new(Term::Atom(Atom::known("tail"))),
            },
            1,
            &Atom::known("m"),
        )
        .unwrap_err();

        assert!(matches!(
            error,
            CoverClientError::UnexpectedReply {
                context: "erly_companion:cover_read/2 count list",
                ..
            }
        ));
    }

    fn proper_list(elements: Vec<Term>) -> Term {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }

    #[test]
    fn parse_count_list_rejects_surplus_counts() {
        let error = parse_count_list(
            proper_list(vec![Term::SmallInteger(1); 3]),
            2,
            &Atom::known("m"),
        )
        .unwrap_err();

        assert!(
            matches!(error, CoverClientError::InstrumentationFailed { .. }),
            "got {error:?}"
        );
    }

    #[test]
    fn parse_count_list_reads_the_single_slot_of_a_module_without_sites() {
        let counts = parse_count_list(
            proper_list(vec![Term::SmallInteger(0)]),
            0,
            &Atom::known("m"),
        )
        .unwrap();

        assert!(counts.is_empty());
    }

    /// A counter past `i32::MAX` arrives as a big integer.
    #[test]
    fn parse_count_list_accepts_counts_beyond_32_bits() {
        let big = Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: (1u64 << 40).to_le_bytes().to_vec(),
        });
        let counts = parse_count_list(proper_list(vec![big]), 1, &Atom::known("m")).unwrap();

        assert_eq!(counts, vec![1 << 40]);
    }

    #[test]
    fn get_object_code_refuses_another_modules_object() {
        let mut rpc = test_rpc();
        let (mut adapter, _sent) = MockAdapter::new(vec![Term::Tuple(vec![
            Term::Atom(Atom::known("other")),
            Term::Binary(BOOL_OPS_BEAM.to_vec()),
            Term::Binary(b"/other.beam".to_vec()),
        ])]);

        let error = rpc_get_object_code(
            &mut rpc,
            &mut adapter,
            &Atom::known("bool_ops"),
            Duration::from_secs(2),
        )
        .unwrap_err();

        assert!(
            matches!(
                error,
                CoverClientError::UnexpectedReply {
                    context: "code:get_object_code/1 module field",
                    ..
                }
            ),
            "got {error:?}"
        );
    }

    // ---- fp_instrument_modules rollback custody ----

    /// Compiled with `+debug_info`: three functions, three Function-mode sites.
    static BOOL_OPS_BEAM: &[u8] =
        include_bytes!("../../../../erly-syntax/tests/fixtures/bool_ops.beam");

    /// The object-code reply for `bool_ops`.
    fn bool_ops_object_code_reply() -> Term {
        Term::Tuple(vec![
            Term::Atom(Atom::known("bool_ops")),
            Term::Binary(BOOL_OPS_BEAM.to_vec()),
            Term::Binary(b"/bool_ops.beam".to_vec()),
        ])
    }

    fn instrument_bool_ops(
        adapter: &mut MockAdapter,
        anchor: Option<&Pid>,
    ) -> (Vec<FormPatchModuleState>, CoverClientError) {
        let mut attempted = 0usize;
        fp_instrument_modules(
            &mut test_rpc(),
            adapter,
            &[Atom::known("bool_ops")],
            CoverageMode::Function,
            anchor,
            &mut attempted,
            Duration::from_secs(2),
        )
        .unwrap_err()
    }

    /// Without an anchor, a lost `cover_instrument` reply leaves the peer's
    /// state unknown. It is reported as such rather than handed to a blind
    /// uncover that would reload code even if nothing was instrumented.
    #[test]
    fn lost_unanchored_instrument_reply_is_uncertain() {
        let (mut adapter, _sent) =
            MockAdapter::replies_then_drop(vec![bool_ops_object_code_reply()]);

        let (acknowledged, error) = instrument_bool_ops(&mut adapter, None);

        assert!(acknowledged.is_empty());
        match error {
            CoverClientError::InstrumentationUncertain { module, source } => {
                assert_eq!(module.as_str(), "bool_ops");
                assert!(
                    matches!(*source, CoverClientError::NodeDown { .. }),
                    "got {source:?}"
                );
            }
            other => panic!("expected an uncertain outcome, got {other:?}"),
        }
    }

    /// With an anchor, the companion registered the teardown before
    /// publishing, so a lost reply is the transport error and the anchor
    /// settles the outcome.
    #[test]
    fn lost_anchored_instrument_reply_is_left_to_the_anchor() {
        let anchor = Pid::new(Atom::known("peer@host"), 42, 0, 1);
        let (mut adapter, _sent) =
            MockAdapter::replies_then_drop(vec![bool_ops_object_code_reply()]);

        let (acknowledged, error) = instrument_bool_ops(&mut adapter, Some(&anchor));

        assert!(acknowledged.is_empty());
        assert!(
            matches!(error, CoverClientError::NodeDown { .. }),
            "got {error:?}"
        );
    }

    /// The companion's typed refusals keep their meaning.
    #[test]
    fn companion_refusals_are_typed() {
        for (reason, expected) in [
            ("already_covered", "AlreadyCovered"),
            ("loaded_code_differs", "LoadedCodeDiffers"),
        ] {
            let (mut adapter, _sent) = MockAdapter::new(vec![
                bool_ops_object_code_reply(),
                Term::Tuple(vec![
                    Term::Atom(Atom::known("error")),
                    Term::Atom(Atom::known(reason)),
                ]),
            ]);

            let (_, error) = instrument_bool_ops(&mut adapter, None);

            let matched = match &error {
                CoverClientError::AlreadyCovered { module } => ("AlreadyCovered", module),
                CoverClientError::LoadedCodeDiffers { module } => ("LoadedCodeDiffers", module),
                other => panic!("{reason}: got {other:?}"),
            };
            assert_eq!(matched.0, expected);
            assert_eq!(matched.1.as_str(), "bool_ops");
        }
    }

    // ---- Module AST builders (no OTP dependency) ----

    fn build_one_function_module(
        module_name: &str,
        func_name: &str,
    ) -> crate::deps::erly_erl_ast::Module {
        use crate::deps::erly_erl_ast::{Anno, Clause, Expr, Form, Module};
        Module {
            name: Atom::known(module_name),
            forms: vec![Form::Function {
                name: Atom::known(func_name),
                arity: 0,
                clauses: vec![Clause {
                    patterns: vec![],
                    guards: vec![],
                    body: vec![Expr::Atom {
                        value: Atom::known("ok"),
                        anno: Anno::new(3),
                    }],
                    anno: Anno::new(3),
                }],
                anno: Anno::new(2),
            }],
        }
    }

    fn build_two_clause_module(
        module_name: &str,
        func_name: &str,
    ) -> crate::deps::erly_erl_ast::Module {
        use crate::deps::erly_erl_ast::{Anno, Clause, Expr, Form, Module};
        Module {
            name: Atom::known(module_name),
            forms: vec![Form::Function {
                name: Atom::known(func_name),
                arity: 1,
                clauses: vec![
                    Clause {
                        patterns: vec![Expr::Atom {
                            value: Atom::known("a"),
                            anno: Anno::new(3),
                        }],
                        guards: vec![],
                        body: vec![Expr::Atom {
                            value: Atom::known("one"),
                            anno: Anno::new(3),
                        }],
                        anno: Anno::new(3),
                    },
                    Clause {
                        patterns: vec![Expr::Atom {
                            value: Atom::known("_"),
                            anno: Anno::new(4),
                        }],
                        guards: vec![],
                        body: vec![Expr::Atom {
                            value: Atom::known("two"),
                            anno: Anno::new(4),
                        }],
                        anno: Anno::new(4),
                    },
                ],
                anno: Anno::new(2),
            }],
        }
    }

    fn build_two_function_module() -> crate::deps::erly_erl_ast::Module {
        use crate::deps::erly_erl_ast::{Anno, Clause, Expr, Form, Module};
        Module {
            name: Atom::known("tabmod"),
            forms: vec![
                Form::Function {
                    name: Atom::known("go"),
                    arity: 0,
                    clauses: vec![Clause {
                        patterns: vec![],
                        guards: vec![],
                        body: vec![Expr::Atom {
                            value: Atom::known("ok"),
                            anno: Anno::new(3),
                        }],
                        anno: Anno::new(3),
                    }],
                    anno: Anno::new(2),
                },
                Form::Function {
                    name: Atom::known("helper"),
                    arity: 1,
                    clauses: vec![Clause {
                        patterns: vec![Expr::Atom {
                            value: Atom::known("x"),
                            anno: Anno::new(4),
                        }],
                        guards: vec![],
                        body: vec![Expr::Atom {
                            value: Atom::known("ok"),
                            anno: Anno::new(4),
                        }],
                        anno: Anno::new(4),
                    }],
                    anno: Anno::new(3),
                },
            ],
        }
    }

    // ---- AST inspection helpers ----

    fn first_bump_args(module: &crate::deps::erly_erl_ast::Module) -> Vec<Expr> {
        use crate::deps::erly_erl_ast::Form;
        for form in &module.forms {
            if let Form::Function { clauses, .. } = form {
                for clause in clauses {
                    if let Some(Expr::Call { args, .. }) = clause.body.first() {
                        return args.clone();
                    }
                }
            }
        }
        vec![]
    }

    fn all_bump_args(module: &crate::deps::erly_erl_ast::Module) -> Vec<Vec<Expr>> {
        use crate::deps::erly_erl_ast::Form;
        let mut result = vec![];
        for form in &module.forms {
            if let Form::Function { clauses, .. } = form {
                for clause in clauses {
                    if let Some(Expr::Call { args, .. }) = clause.body.first() {
                        result.push(args.clone());
                    }
                }
            }
        }
        result
    }

    fn is_remote_call_expr(expr: &Expr, m: &str, f: &str) -> bool {
        match expr {
            Expr::Call { callee, .. } => match callee.as_ref() {
                Expr::Remote {
                    module, function, ..
                } => {
                    matches!(module.as_ref(), Expr::Atom { value, .. } if value.as_str() == m)
                        && matches!(function.as_ref(), Expr::Atom { value, .. } if value.as_str() == f)
                }
                _ => false,
            },
            _ => false,
        }
    }

    // ---- Custom bump closure emits the right Expr shape ----

    /// The Custom bump closure must produce three args:
    /// `persistent_term:get({cover, Module})`, `Index+1` (1-based), `1`.
    #[test]
    fn custom_bump_closure_emits_correct_three_args() {
        let module = Atom::known("mymod");
        let (pass, site_table_ref) =
            build_instrument_pass(CoverageMode::Function, module.clone()).unwrap();
        let erl_module = build_one_function_module("mymod", "f");
        let instrumented = pass.run(erl_module).unwrap();

        let bump_args = first_bump_args(&instrumented);
        assert_eq!(
            bump_args.len(),
            3,
            "bump must have exactly 3 args: {bump_args:?}"
        );

        // Arg 0: persistent_term:get({cover, mymod})
        assert!(
            is_remote_call_expr(&bump_args[0], "persistent_term", "get"),
            "arg 0 must be persistent_term:get(...): {:?}",
            bump_args[0]
        );

        // Arg 1: integer 1 (index 0 + 1; counters are 1-based)
        assert!(
            matches!(&bump_args[1], Expr::Integer { value: 1, .. }),
            "arg 1 must be 1 (first site, 1-based): {:?}",
            bump_args[1]
        );

        // Arg 2: integer 1 (increment)
        assert!(
            matches!(&bump_args[2], Expr::Integer { value: 1, .. }),
            "arg 2 must be 1 (increment): {:?}",
            bump_args[2]
        );

        // `pass` takes &self in run() so it is still live; lock directly.
        let table = site_table_ref.lock().unwrap();
        assert_eq!(table.len(), 1, "one site for f/0");
        assert_eq!(table[0].index, 0);
        assert_eq!(table[0].function.as_str(), "f");
    }

    /// Second site gets index 1 -> arg[1] = 2 (1-based).
    #[test]
    fn custom_bump_second_site_gets_index_two() {
        let module = Atom::known("twoclause");
        let (pass, _) = build_instrument_pass(CoverageMode::Function, module.clone()).unwrap();
        let erl_module = build_two_clause_module("twoclause", "f");
        let instrumented = pass.run(erl_module).unwrap();

        let all_args = all_bump_args(&instrumented);
        assert_eq!(all_args.len(), 2, "two clauses -> two bumps");
        assert!(
            matches!(&all_args[0][1], Expr::Integer { value: 1, .. }),
            "first site arg[1] must be 1: {:?}",
            all_args[0][1]
        );
        assert!(
            matches!(&all_args[1][1], Expr::Integer { value: 2, .. }),
            "second site arg[1] must be 2: {:?}",
            all_args[1][1]
        );
    }

    // ---- Site table correctness ----

    #[test]
    fn site_table_captures_function_arity_clause_index() {
        let module = Atom::known("tabmod");
        let (pass, site_table_ref) =
            build_instrument_pass(CoverageMode::Function, module.clone()).unwrap();
        let erl_module = build_two_function_module();
        pass.run(erl_module).unwrap();
        // `pass` is still live (run takes &self); lock directly.
        let table = site_table_ref.lock().unwrap();
        assert_eq!(table.len(), 2);
        assert_eq!(table[0].function.as_str(), "go");
        assert_eq!(table[0].arity, 0);
        assert_eq!(table[0].clause_index, 0);
        assert_eq!(table[0].index, 0);
        assert_eq!(table[1].function.as_str(), "helper");
        assert_eq!(table[1].arity, 1);
        assert_eq!(table[1].clause_index, 0);
        assert_eq!(table[1].index, 1);
    }

    // ---- Snapshot mapping ----

    #[test]
    fn map_snapshot_function_mode_hit_when_count_nonzero() {
        let sites = make_sites(&[("go", 0, 0, 3), ("helper", 1, 0, 4)]);
        let counts = vec![5u64, 0u64];

        let mc = map_snapshot(
            Atom::known("mymod"),
            &counts,
            &sites,
            CoverageMode::Function,
        );
        assert_eq!(mc.functions.len(), 2);

        let go = mc
            .functions
            .iter()
            .find(|f| f.function.as_str() == "go")
            .unwrap();
        assert!(go.clauses[0].hit, "go/0 must be hit");
        assert_eq!(
            go.clauses[0].call_count, None,
            "Function mode has no call_count"
        );

        let helper = mc
            .functions
            .iter()
            .find(|f| f.function.as_str() == "helper")
            .unwrap();
        assert!(!helper.clauses[0].hit, "helper/1 must not be hit");
    }

    #[test]
    fn map_snapshot_function_counters_mode_has_call_count() {
        let sites = make_sites(&[("go", 0, 0, 3)]);
        let counts = vec![7u64];
        let mc = map_snapshot(
            Atom::known("mymod"),
            &counts,
            &sites,
            CoverageMode::FunctionCounters,
        );
        assert_eq!(mc.functions[0].clauses[0].call_count, Some(7));
    }

    #[test]
    fn map_snapshot_zero_counts_mean_not_hit() {
        let sites = make_sites(&[("go", 0, 0, 3)]);
        let counts = vec![0u64];
        let mc = map_snapshot(
            Atom::known("mymod"),
            &counts,
            &sites,
            CoverageMode::Function,
        );
        assert!(!mc.functions[0].clauses[0].hit);
    }

    #[test]
    fn map_snapshot_branch_mode_produces_branch_and_clause_coverage() {
        // Two arms of a case expression on source line 4, arms at lines 5/6.
        let sites = make_branch_sites(&[
            ("f", 1, 0, 5, 2, 4, BranchKind::Case),
            ("f", 1, 1, 6, 2, 4, BranchKind::Case),
        ]);
        let counts = vec![3u64, 0u64];
        let mc = map_snapshot(
            Atom::known("branchmod"),
            &counts,
            &sites,
            CoverageMode::Branch,
        );
        assert_eq!(mc.functions.len(), 1);
        let fc = &mc.functions[0];
        assert_eq!(fc.branch_coverage.len(), 2);
        assert!(fc.branch_coverage[0].hit);
        assert!(!fc.branch_coverage[1].hit);
        // Form-patch Branch mode always populates call_count (counters:add is
        // unconditional; the raw count is always available).
        assert_eq!(
            fc.branch_coverage[0].call_count,
            Some(3),
            "branch arm with count=3 must have call_count=Some(3)"
        );
        assert_eq!(
            fc.branch_coverage[1].call_count,
            Some(0),
            "unhit branch arm must have call_count=Some(0), not None"
        );
        // Verify real labels and source lines.
        assert_eq!(fc.branch_coverage[0].node_line, 4);
        assert_eq!(fc.branch_coverage[1].node_line, 4);
        match fc.branch_coverage[0].label {
            BranchLabel::Clause { index, total } => {
                assert_eq!(index, 0);
                assert_eq!(total, 2);
            }
        }
        match fc.branch_coverage[1].label {
            BranchLabel::Clause { index, total } => {
                assert_eq!(index, 1);
                assert_eq!(total, 2);
            }
        }
        assert_eq!(fc.branch_coverage[0].branch_kind, BranchKind::Case);
        assert!(!fc.branch_coverage[0].generated);
    }

    // ---- Line / LineCounters on FormPatch -> EveryLine instrumentation ----

    #[test]
    fn line_mode_on_form_patch_builds_pass() {
        // Line mode now succeeds; the pass uses InstrumentSite::EveryLine.
        let result = build_instrument_pass(CoverageMode::Line, Atom::known("m"));
        assert!(result.is_ok(), "Line mode on FormPatch must succeed");
    }

    #[test]
    fn line_counters_mode_on_form_patch_builds_pass() {
        let result = build_instrument_pass(CoverageMode::LineCounters, Atom::known("m"));
        assert!(
            result.is_ok(),
            "LineCounters mode on FormPatch must succeed"
        );
    }

    // ---- map_line_snapshot ----

    #[test]
    fn map_line_snapshot_line_mode_hit_and_no_call_count() {
        // Two sites on different lines; first hit, second not.
        // site: (function, arity, clause_index, line)
        let sites = make_sites(&[("go", 0, 0, 3), ("go", 0, 0, 4)]);
        let counts = vec![2u64, 0u64];
        let mc = map_snapshot(Atom::known("linemod"), &counts, &sites, CoverageMode::Line);
        assert_eq!(mc.functions.len(), 1);
        let fc = &mc.functions[0];
        assert_eq!(
            fc.line_coverage.len(),
            2,
            "two distinct lines -> two entries"
        );
        let lc3 = fc.line_coverage.iter().find(|l| l.line == 3).unwrap();
        let lc4 = fc.line_coverage.iter().find(|l| l.line == 4).unwrap();
        assert!(lc3.hit, "line 3 must be hit");
        assert_eq!(lc3.call_count, None, "Line mode has no call_count");
        assert!(!lc4.hit, "line 4 must not be hit");
        assert_eq!(lc4.call_count, None);
    }

    #[test]
    fn map_line_snapshot_line_counters_mode_has_call_count() {
        let sites = make_sites(&[("go", 0, 0, 3)]);
        let counts = vec![5u64];
        let mc = map_snapshot(
            Atom::known("linecmod"),
            &counts,
            &sites,
            CoverageMode::LineCounters,
        );
        let lc = &mc.functions[0].line_coverage[0];
        assert_eq!(lc.line, 3);
        assert!(lc.hit);
        assert_eq!(lc.call_count, Some(5));
    }

    /// Sites on the same line sum their counts, saturating rather than
    /// overflowing.
    #[test]
    fn map_line_snapshot_same_line_counts_saturate() {
        let sites = make_sites(&[("go", 0, 0, 3), ("go", 0, 0, 3)]);
        let counts = vec![u64::MAX, 2];
        let mc = map_snapshot(
            Atom::known("satmod"),
            &counts,
            &sites,
            CoverageMode::LineCounters,
        );
        let lines = &mc.functions[0].line_coverage;
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].call_count, Some(u64::MAX));
    }

    #[test]
    fn map_line_snapshot_two_functions_produce_separate_entries() {
        // Sites spanning two functions; each function gets its own line_coverage.
        let sites = make_sites(&[("go", 0, 0, 3), ("helper", 1, 0, 4)]);
        let counts = vec![1u64, 1u64];
        let mc = map_snapshot(Atom::known("twomod"), &counts, &sites, CoverageMode::Line);
        assert_eq!(mc.functions.len(), 2);
        let go_fc = mc
            .functions
            .iter()
            .find(|f| f.function.as_str() == "go")
            .unwrap();
        let helper_fc = mc
            .functions
            .iter()
            .find(|f| f.function.as_str() == "helper")
            .unwrap();
        assert_eq!(go_fc.line_coverage.len(), 1);
        assert_eq!(helper_fc.line_coverage.len(), 1);
        assert_eq!(go_fc.line_coverage[0].line, 3);
        assert_eq!(helper_fc.line_coverage[0].line, 4);
    }
}
