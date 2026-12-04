//! Pure functions for the native coverage path.
//!
//! Builds RPC argument terms and parses reply terms for the four OTP 27+
//! `code:` BIFs:
//!
//! - `code:coverage_support/0`
//! - `code:set_coverage_mode/1`
//! - `code:get_coverage/2`
//! - `code:reset_coverage/1`
//!
//! No I/O, no side-effects. All functions are tested directly in
//! `tests/unit.rs`.

use crate::deps::erly_rpc::{is_badrpc, take_badrpc_reason};
use erly_etf::{Term, term_to_u64};
use erly_symbols::Atom;

use crate::cover::blocking::error::CoverClientError;
use crate::cover::blocking::types::{
    CoverPath, CoverageMode, CoverageSnapshot, FunctionCoverage, LineCoverage, ModuleCoverage,
};

// ---------------------------------------------------------------------------
// Stdlib skip set
// ---------------------------------------------------------------------------

/// Modules skipped by `ModuleFilter::All`.
///
/// A *name-based* exclusion filter, not an application-membership check:
/// a module is skipped when its name equals one of these standard
/// application names (or carries the `cover_` prefix below), because
/// instrumenting the coverage machinery itself can produce counter
/// feedback loops or break instrumentation. Modules that merely live in a
/// standard application but carry a different name (stdlib's `lists`, for
/// example) are not matched by this rule and are instrumented.
pub const STDLIB_SKIP_SET: &[&str] = &[
    "kernel",
    "stdlib",
    "compiler",
    "syntax_tools",
    "sasl",
    "tools",
    "runtime_tools",
    "observer",
    "public_key",
    "ssl",
    "crypto",
    "asn1",
];

/// Returns `true` if `module` should be excluded by `ModuleFilter::All`.
///
/// Name-based heuristic: the module name itself is compared against the
/// standard-application skip set plus the `cover_` prefix; application
/// ownership is not consulted.
pub fn is_stdlib_module(module: &Atom) -> bool {
    let s = module.as_str();
    // Skip modules in the application-level skip set.
    if STDLIB_SKIP_SET.contains(&s) {
        return true;
    }
    // Skip the cover machinery itself.
    if s.starts_with("cover_") {
        return true;
    }
    false
}

/// Returns `true` for modules that MUST NOT be instrumented regardless of
/// user filter choice -- instrumenting them breaks the cover server itself
/// (counter feedback loop, instrumentation machinery owner, etc.).
///
/// Matches the `cover_` prefix (`cover_server` and any cover-side helpers).
/// Does NOT include general stdlib apps; that is [`is_stdlib_module`]'s job
/// (used only for `ModuleFilter::All`).
pub fn is_instrumentation_invariant_skip(module: &Atom) -> bool {
    module.as_str().starts_with("cover_")
}

// ---------------------------------------------------------------------------
// Atom helpers
// ---------------------------------------------------------------------------

fn proper_list(elems: Vec<Term>) -> Term {
    if elems.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }
}

// ---------------------------------------------------------------------------
// code:coverage_support/0
// ---------------------------------------------------------------------------

/// Build the RPC args for `code:coverage_support/0`.
///
/// `coverage_support/0` takes no arguments; the args term is `[]`.
pub fn args_coverage_support() -> Term {
    Term::Nil
}

/// Parse the reply from `code:coverage_support/0`.
///
/// Returns the peer's literal capability answer: `true` when the peer's
/// OTP build supports native coverage, `false` when that build does not
/// (an OTP 27+ peer without coverage support answers `false`; this parser
/// never consults a peer version). A `{badrpc, {'EXIT', {undef, _}}}`
/// reply surfaces as `CoverClientError::CoverageSupportUndef` rather than
/// silently returning `false` (consistent with a peer predating OTP 27,
/// without assuming the cause). Any other unexpected reply shape is
/// `CoverClientError::UnexpectedReply`.
pub fn parse_coverage_support(mut reply: Term) -> Result<bool, CoverClientError> {
    if is_badrpc_undef(&reply) {
        return Err(CoverClientError::CoverageSupportUndef);
    }
    // A non-undef `{badrpc, Reason}` (e.g. `{badrpc, nodedown}` or a non-undef
    // EXIT) is a remote crash / nodedown, not a capability signal. Preserve the
    // reason term via the top-level BadRpc variant rather than flattening it.
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(CoverClientError::BadRpc {
            call: "code:coverage_support/0",
            reason: Box::new(reason),
        });
    }
    match &reply {
        Term::Atom(a) if a.as_str() == "true" => Ok(true),
        Term::Atom(a) if a.as_str() == "false" => Ok(false),
        _ => Err(CoverClientError::UnexpectedReply {
            context: "code:coverage_support/0",
            term: erly_etf::describe_term(&reply),
        }),
    }
}

fn is_badrpc_undef(reply: &Term) -> bool {
    is_badrpc(reply).is_some_and(is_exit_undef)
}

fn is_exit_undef(reason: &Term) -> bool {
    let Term::Tuple(elems) = reason else {
        return false;
    };
    if elems.len() != 2 {
        return false;
    }
    let Term::Atom(tag) = &elems[0] else {
        return false;
    };
    if tag.as_str() != "EXIT" {
        return false;
    }
    let Term::Tuple(inner) = &elems[1] else {
        return false;
    };
    // Structured remote-exit shape: {undef, Stack} (a reason/stack pair).
    // An inner tuple with any other arity is not the documented undef
    // form, even when its first element is the `undef` atom.
    inner.len() == 2
        && matches!(inner.first(), Some(Term::Atom(reason)) if reason.as_str() == "undef")
}

// ---------------------------------------------------------------------------
// code:set_coverage_mode/1
// ---------------------------------------------------------------------------

/// Encode a [`CoverageMode`] as the atom OTP expects for
/// `code:set_coverage_mode/1`.
///
/// `Branch` is form-patch only and has no native atom; callers must not
/// encode it via this path.
pub fn mode_to_atom(mode: CoverageMode) -> Atom {
    match mode {
        CoverageMode::Function => Atom::known("function"),
        CoverageMode::FunctionCounters => Atom::known("function_counters"),
        CoverageMode::Line => Atom::known("line"),
        CoverageMode::LineCounters => Atom::known("line_counters"),
        CoverageMode::Branch => {
            unreachable!(
                "Branch mode has no native coverage atom; path selection gates it \
                 to the form-patch path before native encoding is reached"
            )
        }
    }
}

/// Map a [`CoverageMode`] to the `Level` atom expected by
/// `code:get_coverage/2`.
///
/// OTP's `get_coverage/2` takes `Level :: function | line | cover_id_line`
/// (OTP 29 spec) -- never the mode atom (e.g. `function_counters` raises
/// `badarg`). This helper emits only `function` and `line`;
/// `cover_id_line` backs the `cover` tool's id-indexed result and is not
/// emitted here. The mode decides whether values are booleans or
/// integers; the level decides granularity.
pub fn level_atom(mode: CoverageMode) -> Atom {
    match mode {
        CoverageMode::Function | CoverageMode::FunctionCounters => Atom::known("function"),
        CoverageMode::Line | CoverageMode::LineCounters => Atom::known("line"),
        CoverageMode::Branch => {
            unreachable!(
                "Branch mode has no native level atom; path selection gates it \
                 to the form-patch path before native encoding is reached"
            )
        }
    }
}

/// Build the RPC args for `code:set_coverage_mode(Mode)`.
pub fn args_set_coverage_mode(mode: CoverageMode) -> Term {
    proper_list(vec![Term::Atom(mode_to_atom(mode))])
}

/// Build the RPC args for `code:set_coverage_mode(none)`.
///
/// Calling `set_coverage_mode(none)` on the peer changes the default
/// coverage mode for modules subsequently loaded there (OTP's mode setter
/// updates `erts_coverage_mode` and returns the previous default);
/// already-loaded instrumented modules keep their instrumentation and
/// counters until they are reloaded. Called by session `end()` on the
/// native path to set the peer's coverage mode to `none` (it does not
/// restore a previously configured mode).
pub fn args_set_coverage_mode_none() -> Term {
    proper_list(vec![Term::Atom(Atom::known("none"))])
}

/// Parse the reply from `code:set_coverage_mode/1`.
///
/// OTP returns `PreviousMode :: coverage_mode()`: exactly one of `none`,
/// `function`, `function_counters`, `line`, or `line_counters`
/// (`lib/kernel/src/code.erl:424`; the BIF returns `old_mode` from that
/// same set, `erts/emulator/beam/erl_bif_coverage.c:49-96`). The parser is
/// the caller's admission check for a returned mode change, so the atom is
/// validated against that domain: an atom outside it, or any non-atom
/// reply, is `UnexpectedReply`. A `{badrpc, Reason}` envelope is lifted
/// into [`CoverClientError::BadRpc`] with the reason preserved instead of
/// being flattened into a shape description.
pub fn parse_set_coverage_mode(mut reply: Term) -> Result<(), CoverClientError> {
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(CoverClientError::BadRpc {
            call: "code:set_coverage_mode/1",
            reason: Box::new(reason),
        });
    }
    match &reply {
        Term::Atom(a)
            if matches!(
                a.as_str(),
                "none" | "function" | "function_counters" | "line" | "line_counters"
            ) =>
        {
            Ok(())
        }
        _ => Err(CoverClientError::UnexpectedReply {
            context: "code:set_coverage_mode/1",
            term: erly_etf::describe_term(&reply),
        }),
    }
}

// ---------------------------------------------------------------------------
// code:get_coverage/2
// ---------------------------------------------------------------------------

/// Build the RPC args for `code:get_coverage(Level, Module)`.
///
/// This helper emits only the `function` and `line` levels of OTP's
/// `get_coverage/2` (`Level :: function | line | cover_id_line` in the
/// OTP 29 spec; `cover_id_line` backs the `cover` tool's id-indexed
/// result and is not emitted here). `Function`/`FunctionCounters` modes
/// map to `function`; `Line`/`LineCounters` map to `line`. See
/// `level_atom` (crate-private) for the mapping.
pub fn args_get_coverage(mode: CoverageMode, module: &Atom) -> Term {
    proper_list(vec![
        Term::Atom(level_atom(mode)),
        Term::Atom(module.clone()),
    ])
}

/// Parse the reply from `code:get_coverage/2`.
///
/// OTP returns a bare proper list of `{Key, Value}` tuples. Key shapes vary
/// by level:
///
/// - `function` level (`Function` / `FunctionCounters` mode):
///   `{{FName :: atom(), Arity :: integer()}, V}` where V is a boolean (Function
///   mode) or an integer count (FunctionCounters mode).
/// - `line` level (`Line` / `LineCounters` mode):
///   `{Line :: integer(), V}` where V is a boolean or integer count.
///
/// ### Not-instrumented shapes
///
/// When a module was not instrumented (loaded before `set_coverage_mode` was
/// called, or is sticky stdlib), `code:get_coverage/2` raises `badarg` on the
/// remote peer. How that surfaces to us depends on the call path:
///
/// - **Over `rpc:call` (rex path, i.e. the cluster survey):** the rex server
///   wraps the remote exception as `{badrpc, {'EXIT', {badarg, _}}}` -- a
///   3-level nested 2-tuple. This is the shape we see in practice from the
///   cluster cover survey (`ClusterCoverSession::survey`).
/// - **Direct-call path (e.g. some direct-MFA callers):** `{'EXIT', {badarg, _}}`
///   can also appear when the caller drives the BIF directly without going
///   through `rpc:call`.
///
/// Both shapes map to `CoverClientError::NotCovered`; the survey caller skips
/// such modules rather than aborting the whole snapshot.
///
/// A `{badrpc, _}` that does NOT contain a badarg EXIT (e.g. `{badrpc,
/// nodedown}`) surfaces as `BadRpc` with the reason preserved; do not
/// blanket-map all `badrpc` to NotCovered, since that would hide genuine
/// surprises. A non-badarg `EXIT` outside a badrpc envelope is
/// `UnexpectedReply`.
///
/// In `Line` / `LineCounters` mode, OTP line keys are not function-scoped, so
/// the decoded [`ModuleCoverage::functions`] contains a single module-keyed
/// carrier entry (`function = module`, `arity = 0`), including when the
/// returned list is empty (`functions.len() == 1` is not a function count).
///
/// Any other non-list reply is `UnexpectedReply`.
///
/// `CoverageMode::Branch` is form-patch only. The normal native paths gate
/// it before this parser runs (`path.rs` rejects Native/Branch and resolves
/// Auto/Branch to FormPatch), but this parser is a publicly re-exported
/// helper that accepts the full [`CoverageMode`] enum, so an explicit
/// Branch call returns the typed
/// [`CoverClientError::CoverModeUnsupported`] error rather than reaching
/// the decoder.
pub fn parse_get_coverage(
    mode: CoverageMode,
    module: Atom,
    mut reply: Term,
    snapshot: &mut CoverageSnapshot,
) -> Result<(), CoverClientError> {
    if mode == CoverageMode::Branch {
        return Err(CoverClientError::CoverModeUnsupported {
            mode,
            path: CoverPath::Native,
        });
    }

    // Fast path: bare proper list (the normal OTP reply).
    if matches!(&reply, Term::Nil | Term::List { .. }) {
        let mod_cov = decode_coverage_list(mode, module, reply)?;
        snapshot.modules.push(mod_cov);
        return Ok(());
    }

    // 2-tuple discriminator.
    let shape = erly_etf::describe_term(&reply);
    if let Term::Tuple(ref elems) = reply
        && elems.len() == 2
    {
        // Rex (rpc:call) path: {badrpc, {'EXIT', {badarg, _}}}
        // The rex server wraps the remote exception in {badrpc, ...}.
        // We only map to NotCovered when the inner value is an EXIT
        // carrying badarg -- not on arbitrary {badrpc, _} shapes (which
        // could hide genuine surprises like nodedown).
        let is_badrpc = matches!(&elems[0], Term::Atom(a) if a.as_str() == "badrpc");
        if is_badrpc {
            if is_exit_badarg(&elems[1]) {
                return Err(CoverClientError::NotCovered { module });
            }
            // {badrpc, <something-else>}: fall through to the owned-envelope
            // handling below, which moves the reason into `BadRpc` rather
            // than flattening it into UnexpectedReply.
        } else if matches!(&elems[0], Term::Atom(a) if a.as_str() == "EXIT") {
            // Direct-call path: {'EXIT', {badarg, _}}.
            // `code:get_coverage/2` raises `badarg` when the module was not
            // instrumented. On a direct-call path (not via rpc:call) this
            // surfaces as `{'EXIT', {badarg, _}}`. Only map to NotCovered when
            // the inner reason is badarg -- matching the rex-path's
            // is_exit_badarg discipline. A non-badarg EXIT (e.g.
            // {'EXIT', killed}) is not a not-covered signal and stays
            // UnexpectedReply.
            if is_exit_badarg(&reply) {
                return Err(CoverClientError::NotCovered { module });
            }
            // {'EXIT', <something-else>} -- not a not-covered signal.
            return Err(CoverClientError::UnexpectedReply {
                context: "code:get_coverage/2",
                term: shape,
            });
        }
    }

    // A non-badarg `{badrpc, Reason}` envelope is a remote crash or
    // nodedown, not a not-covered signal. Move the owned reason out of the
    // envelope into `BadRpc` instead of cloning it; anything else is
    // `UnexpectedReply`.
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(CoverClientError::BadRpc {
            call: "code:get_coverage/2",
            reason: Box::new(reason),
        });
    }

    Err(CoverClientError::UnexpectedReply {
        context: "code:get_coverage/2",
        term: shape,
    })
}
/// Returns `true` if `term` matches `{'EXIT', {badarg, _}}` -- the inner
/// wrapper that rex places inside `{badrpc, ...}` when a remote call raises
/// badarg.
///
/// The inner reason must be the ordinary two-field `{Reason, Stack}` error
/// shape (`lib/kernel/src/rpc.erl:306-323`) with a proper stack list:
/// `code:get_coverage/2` raises an error-class badarg, never a bare
/// `exit(badarg)`, and a two-field tuple whose second field is not a list
/// is not the documented form (mirrors `is_exit_undef`'s arity discipline).
/// Anything else is not a not-covered signal and stays with its caller's
/// reply-shape reporting.
fn is_exit_badarg(term: &Term) -> bool {
    let Term::Tuple(elems) = term else {
        return false;
    };
    if elems.len() != 2 {
        return false;
    }
    let is_exit = matches!(&elems[0], Term::Atom(a) if a.as_str() == "EXIT");
    if !is_exit {
        return false;
    }
    // Inner: {badarg, Stack}
    let Term::Tuple(inner) = &elems[1] else {
        return false;
    };
    inner.len() == 2
        && matches!(inner.first(), Some(Term::Atom(a)) if a.as_str() == "badarg")
        && erly_etf::expect_list_ref(&inner[1]).is_ok()
}

/// Decode the bare coverage list returned by `code:get_coverage/2` into a
/// [`ModuleCoverage`].
///
/// OTP returns a bare proper list of `{Key, Value}` tuples (NOT wrapped in
/// `{ok, ...}`). Key/value shapes depend on the active level:
///
/// - Function level (`Function` / `FunctionCounters` mode):
///   `{{FName :: atom(), Arity :: integer()}, V}` where V is a boolean atom
///   (`true` / `false`) or an integer count: the loaded module's own
///   instrumentation mode decides, not the session's selection. OTP reports
///   function-level granularity; there is no per-clause breakdown. The
///   decoded value lands on `FunctionCoverage::{hit, call_count}` (with
///   `clauses` empty) so the model carries the same shape OTP emits, with no
///   fabricated clause dimension.
/// - Line level (`Line` / `LineCounters` mode):
///   `{Line :: integer(), V}` where V is a boolean or integer count. The line
///   key is a bare integer, NOT `{FName, Arity, Line}`. OTP line coverage is
///   not function-keyed; we collect all `LineCoverage` items under a single
///   placeholder `FunctionCoverage` (function = module atom, arity = 0) so
///   the existing `ModuleCoverage` shape can hold them without structural
///   changes. Exactly one placeholder carrier is emitted per module,
///   including when the decoded list is empty, so in line mode
///   `functions.len()` is 1 and must not be read as a function count.
fn decode_coverage_list(
    mode: CoverageMode,
    module: Atom,
    list_term: Term,
) -> Result<ModuleCoverage, CoverClientError> {
    let list_shape = erly_etf::describe_term(&list_term);
    let items = collect_list(list_term).ok_or_else(|| CoverClientError::UnexpectedReply {
        context: "code:get_coverage/2 list",
        term: list_shape,
    })?;

    match mode {
        CoverageMode::Function | CoverageMode::FunctionCounters => {
            // Each item: {{FName, Arity}, V}  where V = boolean | integer.
            // OTP reports per-function (no clause dimension), so the data
            // lands on `FunctionCoverage::{hit, call_count}` and `clauses`
            // stays empty. One output row per input item, so reserve the
            // known count up front.
            let mut functions: Vec<FunctionCoverage> = Vec::with_capacity(items.len());
            for item in items {
                let mut kv = erly_etf::into_tuple(item, 2)
                    .map_err(|shape| CoverClientError::UnexpectedReply {
                        context: "code:get_coverage/2 function item",
                        term: shape,
                    })?
                    .into_iter();
                let key = kv.next().expect("2-tuple has a first element");
                let value = kv.next().expect("2-tuple has a second element");
                let (function, arity) = decode_fa_key(key)?;
                let (hit, call_count) = decode_bool_or_count(&value)?;
                functions.push(FunctionCoverage {
                    function,
                    arity,
                    hit: Some(hit),
                    call_count,
                    clauses: Vec::new(),
                    line_coverage: Vec::new(),
                    branch_coverage: Vec::new(),
                });
            }
            Ok(ModuleCoverage {
                module,
                // OTP's native coverage BIF (`code:get_coverage/2`) does not
                // return a source path. Resolving it would require a separate
                // `code:which/1` (or `module_info(compile)`) RPC per module,
                // doubling the per-module RPC fan-out for marginal accuracy
                // gain -- the convention `<module>.erl` covers the common
                // case. A higher-layer cover-report renderer synthesises the
                // `<module>.erl` path when `file` is `None`. A caller that
                // needs the actual loaded-BEAM path issues `code:which/1`
                // themselves with the module list.
                file: None,
                functions,
            })
        }

        CoverageMode::Line | CoverageMode::LineCounters => {
            // Each item: {Line :: integer(), V}  where V = boolean | integer
            // OTP line coverage is not function-keyed; collect all LineCoverage
            // items under a single placeholder FunctionCoverage so the snapshot
            // shape can hold them. One output row per input item, so reserve
            // the known count up front.
            let mut line_coverage: Vec<LineCoverage> = Vec::with_capacity(items.len());
            for item in items {
                let mut kv = erly_etf::into_tuple(item, 2)
                    .map_err(|shape| CoverClientError::UnexpectedReply {
                        context: "code:get_coverage/2 line item",
                        term: shape,
                    })?
                    .into_iter();
                let line = kv.next().expect("2-tuple has a first element");
                let value = kv.next().expect("2-tuple has a second element");
                let line = decode_arity(&line)?;
                let (hit, call_count) = decode_bool_or_count(&value)?;
                line_coverage.push(LineCoverage {
                    line,
                    hit,
                    call_count,
                });
            }
            // Single placeholder function holds all line hits for this
            // module (emitted even when the list decoded to no rows).
            let placeholder = FunctionCoverage {
                function: module.clone(),
                arity: 0,
                hit: None,
                call_count: None,
                clauses: Vec::new(),
                line_coverage,
                branch_coverage: Vec::new(),
            };
            Ok(ModuleCoverage {
                module,
                file: None,
                functions: vec![placeholder],
            })
        }

        CoverageMode::Branch => {
            // Branch is form-patch only; `parse_get_coverage` rejects it
            // with a typed error before this decoder runs, so reaching
            // this arm is an internal invariant violation.
            unreachable!(
                "Branch mode is form-patch only; parse_get_coverage rejects it \
                 before decode_coverage_list is reached on the native path"
            )
        }
    }
}

fn decode_fa_key(key: Term) -> Result<(Atom, u32), CoverClientError> {
    let elems =
        erly_etf::into_tuple(key, 2).map_err(|shape| CoverClientError::UnexpectedReply {
            context: "code:get_coverage/2 FA key",
            term: shape,
        })?;
    let fname = decode_atom(&elems[0])?;
    let arity = decode_arity(&elems[1])?;
    Ok((fname, arity))
}

fn decode_atom(t: &Term) -> Result<Atom, CoverClientError> {
    match t {
        Term::Atom(a) => Ok(a.clone()),
        other => Err(CoverClientError::UnexpectedReply {
            context: "code:get_coverage/2 atom key",
            term: erly_etf::describe_term(other),
        }),
    }
}

/// Decode an arity or line integer from a coverage reply term.
///
/// Accepts non-negative integer terms that fit in `u32`. Values that exceed
/// `u32::MAX` surface as `UnexpectedReply` rather than truncating silently;
/// OTP arities and source-line numbers are always well within `u32::MAX`, so
/// an out-of-range value signals a malformed reply.
fn decode_arity(t: &Term) -> Result<u32, CoverClientError> {
    term_to_u64(t)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| CoverClientError::UnexpectedReply {
            context: "code:get_coverage/2 arity/line integer",
            term: erly_etf::describe_term(t),
        })
}

/// Decode a coverage value term: `true` / `false` boolean atom or an
/// integer count.
///
/// The *value decides*, not the session's configured mode: OTP's native
/// coverage BIF chooses the reply form from the loaded module's own
/// instrumentation mode (`erts/emulator/beam/erl_bif_coverage.c`), which
/// can differ from the future-load default this session selected. A
/// boolean decodes as a hit flag, an integer as a call count.
///
/// Returns `(hit, call_count)` where `call_count` is `Some(n)` for an
/// integer value and `None` for a boolean value.
fn decode_bool_or_count(t: &Term) -> Result<(bool, Option<u64>), CoverClientError> {
    match t {
        Term::Atom(a) if a.as_str() == "true" => Ok((true, None)),
        Term::Atom(a) if a.as_str() == "false" => Ok((false, None)),
        Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_) => {
            let count = term_to_u64(t).ok_or_else(|| CoverClientError::UnexpectedReply {
                context: "code:get_coverage/2 integer count",
                term: erly_etf::describe_term(t),
            })?;
            Ok((count > 0, Some(count)))
        }
        _ => Err(CoverClientError::UnexpectedReply {
            context: "code:get_coverage/2 value",
            term: erly_etf::describe_term(t),
        }),
    }
}

/// Move a proper or nil Erlang list term into a `Vec<Term>`.
/// Returns `None` for improper lists or non-list terms.
fn collect_list(mut t: Term) -> Option<Vec<Term>> {
    match &mut t {
        Term::Nil => Some(Vec::new()),
        Term::List { elements, tail } => {
            if matches!(tail.as_ref(), Term::Nil) {
                Some(std::mem::take(elements))
            } else {
                None
            }
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// erlang:loaded/0
// ---------------------------------------------------------------------------

/// Parse the reply from `erlang:loaded/0` into a list of module atoms.
///
/// The caller is responsible for issuing the RPC and checking for `{badrpc, _}`
/// before calling this function. Returns the list of loaded module atoms on
/// success; `UnexpectedReply` if the reply is not a proper list of atoms.
pub fn parse_loaded_modules(reply: Term) -> Result<Vec<Atom>, CoverClientError> {
    let reply_shape = erly_etf::describe_term(&reply);
    let items = collect_list(reply).ok_or_else(|| CoverClientError::UnexpectedReply {
        context: "erlang:loaded/0",
        term: reply_shape,
    })?;
    let mut modules = Vec::with_capacity(items.len());
    for item in items {
        match &item {
            Term::Atom(a) => modules.push(a.clone()),
            other => {
                return Err(CoverClientError::UnexpectedReply {
                    context: "erlang:loaded/0 atom",
                    term: erly_etf::describe_term(other),
                });
            }
        }
    }
    Ok(modules)
}

// ---------------------------------------------------------------------------
// code:reset_coverage/1
// ---------------------------------------------------------------------------

/// Build the RPC args for `code:reset_coverage(Module)`.
pub fn args_reset_coverage(module: &Atom) -> Term {
    proper_list(vec![Term::Atom(module.clone())])
}

/// Parse the reply from `code:reset_coverage/1`.
///
/// `code:reset_coverage/1` (OTP 27+) returns the atom `ok` on success. On
/// error (e.g. module not loaded with coverage enabled) the NIF raises
/// `badarg`, which surfaces over `rpc:call` as
/// `{badrpc, {'EXIT', {badarg, _}}}` -- never as `{error, Reason}`. Any
/// non-`ok` shape is therefore `UnexpectedReply`.
pub fn parse_reset_coverage(reply: Term) -> Result<(), CoverClientError> {
    match &reply {
        Term::Atom(a) if a.as_str() == "ok" => Ok(()),
        _ => Err(CoverClientError::UnexpectedReply {
            context: "code:reset_coverage/1",
            term: erly_etf::describe_term(&reply),
        }),
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cover::blocking::types::CoverPath;
    use erly_etf::Term;

    #[test]
    fn coverage_support_true() {
        let reply = Term::Atom(Atom::known("true"));
        assert!(parse_coverage_support(reply).unwrap());
    }

    #[test]
    fn coverage_support_false() {
        let reply = Term::Atom(Atom::known("false"));
        assert!(!parse_coverage_support(reply).unwrap());
    }

    #[test]
    fn coverage_support_undef_surfaces_as_coverage_support_undef_error() {
        // Pre-OTP 27: code:coverage_support/0 is undefined.
        // Must surface loudly (CoverageSupportUndef) rather than silently
        // returning false -- per ecosystem-citizenship discipline (fail loud
        // on unsupported OTP version, don't lie about capability).
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("badrpc")),
            Term::Tuple(vec![
                Term::Atom(Atom::known("EXIT")),
                Term::Tuple(vec![Term::Atom(Atom::known("undef")), Term::Nil]),
            ]),
        ]);
        assert!(matches!(
            parse_coverage_support(reply),
            Err(CoverClientError::CoverageSupportUndef)
        ));
    }

    #[test]
    fn coverage_support_other_badrpc_lifts_to_bad_rpc() {
        // A non-undef badrpc (remote crash / nodedown) is not a capability
        // signal: it surfaces as the top-level BadRpc variant with the reason
        // term preserved, not flattened into UnexpectedReply.
        let inner = Term::Tuple(vec![
            Term::Atom(Atom::known("EXIT")),
            Term::Atom(Atom::known("badarg")),
        ]);
        let reply = Term::Tuple(vec![Term::Atom(Atom::known("badrpc")), inner.clone()]);
        match parse_coverage_support(reply) {
            Err(CoverClientError::BadRpc { call, reason }) => {
                assert_eq!(call, "code:coverage_support/0");
                assert_eq!(reason.as_ref(), &inner, "reason term not preserved");
            }
            other => panic!("expected BadRpc, got {other:?}"),
        }
    }

    #[test]
    fn coverage_support_unexpected() {
        let reply = Term::Atom(Atom::known("maybe"));
        assert!(matches!(
            parse_coverage_support(reply),
            Err(CoverClientError::UnexpectedReply { .. })
        ));
    }

    #[test]
    fn coverage_support_undef_wrong_inner_arity_is_not_capability_signal() {
        // A structured EXIT whose inner tuple lacks the documented
        // {Reason, Stack} arity is not the undef capability signal, even
        // though its first element is the `undef` atom: classifying it as
        // capability absence would fabricate a capability fact. It surfaces
        // as the preserved BadRpc reason instead.
        let inner = Term::Tuple(vec![
            Term::Atom(Atom::known("undef")),
            Term::Nil,
            Term::Atom(Atom::known("extra")),
        ]);
        let expected_reason = Term::Tuple(vec![Term::Atom(Atom::known("EXIT")), inner.clone()]);
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("badrpc")),
            expected_reason.clone(),
        ]);
        match parse_coverage_support(reply) {
            Err(CoverClientError::BadRpc { reason, .. }) => {
                assert_eq!(
                    reason.as_ref(),
                    &expected_reason,
                    "reason term not preserved"
                );
            }
            other => panic!("expected BadRpc, got {other:?}"),
        }
    }

    #[test]
    fn coverage_value_form_decides_bool_or_count() {
        // The value decides, not the configured mode: OTP picks the reply
        // form from the loaded module's own instrumentation mode.
        let boolean = Term::Atom(Atom::known("true"));
        assert_eq!(decode_bool_or_count(&boolean).unwrap(), (true, None));
        let integer = Term::SmallInteger(7);
        assert_eq!(decode_bool_or_count(&integer).unwrap(), (true, Some(7)));
        let zero = Term::SmallInteger(0);
        assert_eq!(decode_bool_or_count(&zero).unwrap(), (false, Some(0)));
        let bad = Term::Atom(Atom::known("maybe"));
        assert!(matches!(
            decode_bool_or_count(&bad),
            Err(CoverClientError::UnexpectedReply { .. })
        ));
    }

    #[test]
    fn get_coverage_mixed_values_decode_regardless_of_configured_mode() {
        // The session configured Function mode, but the peer answers one
        // integer count and one boolean (the loaded module's own
        // instrumentation mode decides the form per module). parse_get_coverage
        // must decode both without fabricating or rejecting either.
        let reply = Term::List {
            elements: vec![
                Term::Tuple(vec![
                    Term::Tuple(vec![Term::Atom(Atom::known("run")), Term::SmallInteger(1)]),
                    Term::SmallInteger(3),
                ]),
                Term::Tuple(vec![
                    Term::Tuple(vec![Term::Atom(Atom::known("skip")), Term::SmallInteger(0)]),
                    Term::Atom(Atom::known("false")),
                ]),
            ],
            tail: Box::new(Term::Nil),
        };
        let mut snap = CoverageSnapshot {
            modules: Vec::new(),
            mode: CoverageMode::Function,
            path_used: CoverPath::Native,
            at: std::time::SystemTime::now(),
        };
        parse_get_coverage(
            CoverageMode::Function,
            Atom::known("mymod"),
            reply,
            &mut snap,
        )
        .expect("mixed-value reply decodes");
        assert_eq!(snap.modules.len(), 1);
        let functions = &snap.modules[0].functions;
        assert_eq!(functions.len(), 2);
        assert_eq!(functions[0].hit, Some(true));
        assert_eq!(functions[0].call_count, Some(3));
        assert_eq!(functions[1].hit, Some(false));
        assert_eq!(functions[1].call_count, None);
    }

    #[test]
    fn set_coverage_mode_ok() {
        let reply = Term::Atom(Atom::known("function"));
        assert!(parse_set_coverage_mode(reply).is_ok());
    }

    #[test]
    fn set_coverage_mode_unexpected() {
        let reply = Term::SmallInteger(42);
        assert!(matches!(
            parse_set_coverage_mode(reply),
            Err(CoverClientError::UnexpectedReply { .. })
        ));
    }

    #[test]
    fn set_coverage_mode_badrpc_preserves_reason() {
        // A {badrpc, Reason} envelope must keep the remote reason for the
        // caller's error category instead of collapsing into a shape
        // description.
        let inner = Term::Tuple(vec![
            Term::Atom(Atom::known("EXIT")),
            Term::Tuple(vec![Term::Atom(Atom::known("badarg")), Term::Nil]),
        ]);
        let reply = Term::Tuple(vec![Term::Atom(Atom::known("badrpc")), inner.clone()]);
        match parse_set_coverage_mode(reply) {
            Err(CoverClientError::BadRpc { call, reason }) => {
                assert_eq!(call, "code:set_coverage_mode/1");
                assert_eq!(reason.as_ref(), &inner, "reason term not preserved");
            }
            other => panic!("expected BadRpc, got {other:?}"),
        }
    }

    #[test]
    fn set_coverage_mode_atom_outside_mode_domain_is_unexpected_reply() {
        // The setter returns the previous mode from exactly coverage_mode()
        // (code.erl:424); an atom outside that domain is not a mode-change
        // acknowledgement.
        let reply = Term::Atom(Atom::known("sometimes"));
        assert!(matches!(
            parse_set_coverage_mode(reply),
            Err(CoverClientError::UnexpectedReply { .. })
        ));
    }

    #[test]
    fn set_coverage_mode_accepts_every_documented_mode_atom() {
        for name in [
            "none",
            "function",
            "function_counters",
            "line",
            "line_counters",
        ] {
            let reply = Term::Atom(Atom::known(name));
            assert!(
                parse_set_coverage_mode(reply).is_ok(),
                "{name} is in the documented coverage_mode() domain"
            );
        }
    }

    #[test]
    fn get_coverage_branch_mode_returns_typed_unsupported_error() {
        // Branch is form-patch only. The exported parser accepts the full
        // CoverageMode enum, so an explicit Branch call must return the
        // typed unsupported-mode error instead of reaching the decoder.
        let reply = Term::Nil;
        let mut snap = CoverageSnapshot {
            modules: Vec::new(),
            mode: CoverageMode::Branch,
            path_used: CoverPath::Native,
            at: std::time::SystemTime::now(),
        };
        assert!(matches!(
            parse_get_coverage(CoverageMode::Branch, Atom::known("mymod"), reply, &mut snap),
            Err(CoverClientError::CoverModeUnsupported {
                mode: CoverageMode::Branch,
                path: CoverPath::Native,
            })
        ));
    }

    #[test]
    fn reset_coverage_ok() {
        let reply = Term::Atom(Atom::known("ok"));
        assert!(parse_reset_coverage(reply).is_ok());
    }

    #[test]
    fn get_coverage_badrpc_exit_badarg_is_not_covered() {
        // Over rpc:call (rex path): {badrpc, {'EXIT', {badarg, []}}}
        // This is the real shape we see from ClusterCoverSession::survey when
        // a peer module was loaded before set_coverage_mode.
        let exit_badarg = Term::Tuple(vec![
            Term::Atom(Atom::known("EXIT")),
            Term::Tuple(vec![Term::Atom(Atom::known("badarg")), Term::Nil]),
        ]);
        let reply = Term::Tuple(vec![Term::Atom(Atom::known("badrpc")), exit_badarg]);
        let mut snap = CoverageSnapshot {
            modules: Vec::new(),
            mode: CoverageMode::Function,
            path_used: CoverPath::Native,
            at: std::time::SystemTime::now(),
        };
        assert!(matches!(
            parse_get_coverage(
                CoverageMode::Function,
                Atom::known("mymod"),
                reply,
                &mut snap
            ),
            Err(CoverClientError::NotCovered { .. })
        ));
    }

    #[test]
    fn get_coverage_badrpc_other_lifts_to_bad_rpc() {
        // {badrpc, nodedown} -- NOT a not-covered signal. A non-special badrpc
        // envelope surfaces as the top-level BadRpc variant with the reason
        // term (`nodedown`) preserved, not flattened into UnexpectedReply.
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("badrpc")),
            Term::Atom(Atom::known("nodedown")),
        ]);
        let mut snap = CoverageSnapshot {
            modules: Vec::new(),
            mode: CoverageMode::Function,
            path_used: CoverPath::Native,
            at: std::time::SystemTime::now(),
        };
        match parse_get_coverage(
            CoverageMode::Function,
            Atom::known("mymod"),
            reply,
            &mut snap,
        ) {
            Err(CoverClientError::BadRpc { call, reason }) => {
                assert_eq!(call, "code:get_coverage/2");
                assert!(
                    matches!(reason.as_ref(), Term::Atom(a) if a.as_str() == "nodedown"),
                    "reason term not preserved: {reason:?}"
                );
            }
            other => panic!("expected BadRpc, got {other:?}"),
        }
    }

    #[test]
    fn get_coverage_exit_reply_is_not_covered() {
        // {'EXIT', {badarg, _}} -- module loaded before set_coverage_mode.
        // This shape also appears on direct-call paths (not via rpc:call).
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("EXIT")),
            Term::Tuple(vec![Term::Atom(Atom::known("badarg")), Term::Nil]),
        ]);
        let mut snap = CoverageSnapshot {
            modules: Vec::new(),
            mode: CoverageMode::Function,
            path_used: CoverPath::Native,
            at: std::time::SystemTime::now(),
        };
        assert!(matches!(
            parse_get_coverage(
                CoverageMode::Function,
                Atom::known("mymod"),
                reply,
                &mut snap
            ),
            Err(CoverClientError::NotCovered { .. })
        ));
    }

    #[test]
    fn get_coverage_bare_badarg_exit_is_not_a_not_covered_signal() {
        // {'EXIT', badarg} with a bare atom reason is a distinct exception
        // class that code:get_coverage/2 does not produce; only the
        // two-field {badarg, Stack} error shape classifies as NotCovered.
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("EXIT")),
            Term::Atom(Atom::known("badarg")),
        ]);
        let mut snap = CoverageSnapshot {
            modules: Vec::new(),
            mode: CoverageMode::Function,
            path_used: CoverPath::Native,
            at: std::time::SystemTime::now(),
        };
        assert!(matches!(
            parse_get_coverage(
                CoverageMode::Function,
                Atom::known("mymod"),
                reply,
                &mut snap
            ),
            Err(CoverClientError::UnexpectedReply { .. })
        ));
    }

    #[test]
    fn get_coverage_badrpc_bare_badarg_exit_lifts_to_bad_rpc() {
        // {badrpc, {'EXIT', badarg}}: a bare inner atom is not the
        // documented two-field error shape, so the envelope reason stays
        // in BadRpc rather than becoming a not-covered classification.
        let inner = Term::Tuple(vec![
            Term::Atom(Atom::known("EXIT")),
            Term::Atom(Atom::known("badarg")),
        ]);
        let reply = Term::Tuple(vec![Term::Atom(Atom::known("badrpc")), inner.clone()]);
        let mut snap = CoverageSnapshot {
            modules: Vec::new(),
            mode: CoverageMode::Function,
            path_used: CoverPath::Native,
            at: std::time::SystemTime::now(),
        };
        match parse_get_coverage(
            CoverageMode::Function,
            Atom::known("mymod"),
            reply,
            &mut snap,
        ) {
            Err(CoverClientError::BadRpc { call, reason }) => {
                assert_eq!(call, "code:get_coverage/2");
                assert_eq!(reason.as_ref(), &inner, "reason term not preserved");
            }
            other => panic!("expected BadRpc, got {other:?}"),
        }
    }

    #[test]
    fn get_coverage_badrpc_badarg_with_non_list_stack_is_not_not_covered() {
        // {badrpc, {'EXIT', {badarg, not_a_stack}}}: a two-field tuple
        // whose second field is not the documented stack list is not a
        // not-covered signal: classifying it as NotCovered would let the
        // module disappear from a snapshot on a malformed reply.
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("badrpc")),
            Term::Tuple(vec![
                Term::Atom(Atom::known("EXIT")),
                Term::Tuple(vec![
                    Term::Atom(Atom::known("badarg")),
                    Term::Atom(Atom::known("not_a_stack")),
                ]),
            ]),
        ]);
        let mut snap = CoverageSnapshot {
            modules: Vec::new(),
            mode: CoverageMode::Function,
            path_used: CoverPath::Native,
            at: std::time::SystemTime::now(),
        };
        match parse_get_coverage(
            CoverageMode::Function,
            Atom::known("mymod"),
            reply,
            &mut snap,
        ) {
            Err(CoverClientError::BadRpc { reason, .. }) => {
                assert!(
                    matches!(reason.as_ref(), Term::Tuple(_)),
                    "the malformed EXIT reason must stay in the BadRpc envelope, got {reason:?}"
                );
            }
            Err(CoverClientError::NotCovered { .. }) => {
                panic!("a non-list stack must not classify as NotCovered");
            }
            other => panic!("expected BadRpc, got {other:?}"),
        }
    }

    #[test]
    fn get_coverage_function_mode_bare_list() {
        // OTP returns: [{{my_fun, 0}, true}]   (Function mode = booleans)
        let key = Term::Tuple(vec![Term::Atom(Atom::known("my_fun")), Term::Integer(0)]);
        let item = Term::Tuple(vec![key, Term::Atom(Atom::known("true"))]);
        let list = Term::List {
            elements: vec![item],
            tail: Box::new(Term::Nil),
        };
        let mut snap = CoverageSnapshot {
            modules: Vec::new(),
            mode: CoverageMode::Function,
            path_used: CoverPath::Native,
            at: std::time::SystemTime::now(),
        };
        parse_get_coverage(
            CoverageMode::Function,
            Atom::known("mymod"),
            list,
            &mut snap,
        )
        .unwrap();
        assert_eq!(snap.modules.len(), 1);
        assert_eq!(snap.modules[0].functions.len(), 1);
        let f = &snap.modules[0].functions[0];
        assert_eq!(f.function.as_str(), "my_fun");
        assert_eq!(f.arity, 0);
        // Native function mode reports per-function data; the new
        // function-level `hit` / `call_count` slots carry it and `clauses`
        // stays empty (no per-clause dimension in the OTP BIF).
        assert!(f.clauses.is_empty());
        assert_eq!(f.hit, Some(true), "true => hit");
        assert_eq!(f.call_count, None);
    }

    #[test]
    fn get_coverage_function_counters_mode_bare_list() {
        // OTP returns: [{{my_fun, 0}, 3}]   (FunctionCounters mode = integers)
        let key = Term::Tuple(vec![Term::Atom(Atom::known("my_fun")), Term::Integer(0)]);
        let item = Term::Tuple(vec![key, Term::Integer(3)]);
        let list = Term::List {
            elements: vec![item],
            tail: Box::new(Term::Nil),
        };
        let mut snap = CoverageSnapshot {
            modules: Vec::new(),
            mode: CoverageMode::FunctionCounters,
            path_used: CoverPath::Native,
            at: std::time::SystemTime::now(),
        };
        parse_get_coverage(
            CoverageMode::FunctionCounters,
            Atom::known("mymod"),
            list,
            &mut snap,
        )
        .unwrap();
        assert_eq!(snap.modules.len(), 1);
        let f = &snap.modules[0].functions[0];
        assert!(f.clauses.is_empty());
        assert_eq!(f.hit, Some(true), "count=3 => hit");
        assert_eq!(f.call_count, Some(3));
    }

    #[test]
    fn get_coverage_line_mode_bare_list() {
        // OTP returns: [{3, true}, {4, false}]   (Line mode = booleans)
        let item1 = Term::Tuple(vec![Term::Integer(3), Term::Atom(Atom::known("true"))]);
        let item2 = Term::Tuple(vec![Term::Integer(4), Term::Atom(Atom::known("false"))]);
        let list = Term::List {
            elements: vec![item1, item2],
            tail: Box::new(Term::Nil),
        };
        let mut snap = CoverageSnapshot {
            modules: Vec::new(),
            mode: CoverageMode::Line,
            path_used: CoverPath::Native,
            at: std::time::SystemTime::now(),
        };
        parse_get_coverage(CoverageMode::Line, Atom::known("mymod"), list, &mut snap).unwrap();
        assert_eq!(snap.modules.len(), 1);
        // All lines under a single placeholder function.
        assert_eq!(snap.modules[0].functions.len(), 1);
        let lines = &snap.modules[0].functions[0].line_coverage;
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].line, 3);
        assert!(lines[0].hit);
        assert_eq!(lines[1].line, 4);
        assert!(!lines[1].hit);
    }

    #[test]
    fn loaded_modules_accepts_the_otp_proper_list_shape() {
        let reply = Term::List {
            elements: vec![
                Term::Atom(Atom::known("kernel")),
                Term::Atom(Atom::known("my_worker")),
            ],
            tail: Box::new(Term::Nil),
        };

        let modules = parse_loaded_modules(reply).unwrap();

        assert_eq!(
            modules.iter().map(Atom::as_str).collect::<Vec<_>>(),
            ["kernel", "my_worker"]
        );
    }

    #[test]
    fn loaded_modules_rejects_improper_lists_and_non_atoms() {
        let improper = Term::List {
            elements: vec![Term::Atom(Atom::known("kernel"))],
            tail: Box::new(Term::Atom(Atom::known("tail"))),
        };
        assert!(matches!(
            parse_loaded_modules(improper),
            Err(CoverClientError::UnexpectedReply {
                context: "erlang:loaded/0",
                ..
            })
        ));

        let non_atom = Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::Nil),
        };
        assert!(matches!(
            parse_loaded_modules(non_atom),
            Err(CoverClientError::UnexpectedReply {
                context: "erlang:loaded/0 atom",
                ..
            })
        ));
    }

    #[test]
    fn is_stdlib_module_kernel() {
        assert!(is_stdlib_module(&Atom::known("kernel")));
    }

    #[test]
    fn is_stdlib_module_cover_prefixed() {
        assert!(is_stdlib_module(&Atom::known("cover_server")));
    }

    #[test]
    fn is_stdlib_module_user_module() {
        assert!(!is_stdlib_module(&Atom::known("my_worker")));
    }

    #[test]
    fn is_instrumentation_invariant_skip_matches_cover_prefix() {
        // cover_server and future cover_* helpers must never be instrumented.
        assert!(is_instrumentation_invariant_skip(&Atom::known(
            "cover_server"
        )));
        // "cover" without underscore suffix is NOT in the invariant set.
        assert!(!is_instrumentation_invariant_skip(&Atom::known("cover")));
        // Modules with "cover_" in the middle are not affected.
        assert!(!is_instrumentation_invariant_skip(&Atom::known(
            "my_cover_thing"
        )));
    }
}
