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

use erly_etf::{Term, term_to_u64};
use erly_rpc::is_badrpc;
use erly_symbols::Atom;

use crate::error::CoverClientError;
use crate::types::{
    CoverageMode, CoverageSnapshot, FunctionCoverage, LineCoverage, ModuleCoverage,
};

// ---------------------------------------------------------------------------
// Stdlib skip set
// ---------------------------------------------------------------------------

/// Modules skipped by `ModuleFilter::All`.
///
/// OTP standard applications that must not be instrumented: instrumenting
/// kernel / stdlib can produce counter feedback loops or break the
/// instrumentation machinery itself. Any module whose name starts with
/// `cover_` is also excluded because that is likely OTP's own coverage server.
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

// ---------------------------------------------------------------------------
// Atom helpers
// ---------------------------------------------------------------------------

pub fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits OTP cap")
}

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
/// Returns `true` when the peer replied `true`, `false` for `false` or an OTP
/// release old enough that `code:coverage_support/0` is undefined.
/// Any other reply shape is `CoverClientError::UnexpectedReply`.
pub fn parse_coverage_support(reply: Term) -> Result<bool, CoverClientError> {
    if is_badrpc_undef(&reply) {
        return Ok(false);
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
    matches!(inner.first(), Some(Term::Atom(reason)) if reason.as_str() == "undef")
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
        CoverageMode::Function => atom("function"),
        CoverageMode::FunctionCounters => atom("function_counters"),
        CoverageMode::Line => atom("line"),
        CoverageMode::LineCounters => atom("line_counters"),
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
/// OTP's `get_coverage/2` takes `Level :: function | line` ONLY -- never
/// the mode atom (e.g. `function_counters` raises `badarg`). The mode
/// decides whether values are booleans or integers; the level decides
/// granularity.
pub fn level_atom(mode: CoverageMode) -> Atom {
    match mode {
        CoverageMode::Function | CoverageMode::FunctionCounters => atom("function"),
        CoverageMode::Line | CoverageMode::LineCounters => atom("line"),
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

/// Parse the reply from `code:set_coverage_mode/1`.
///
/// OTP returns `PreviousMode :: coverage_mode()` (an atom). We accept any
/// atom; we do not validate the previous mode since consumers do not need it.
pub fn parse_set_coverage_mode(reply: Term) -> Result<(), CoverClientError> {
    match &reply {
        Term::Atom(_) => Ok(()),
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
/// `get_coverage/2` takes `Level :: function | line`, not the mode atom.
/// `Function`/`FunctionCounters` modes map to `function`; `Line`/`LineCounters`
/// map to `line`. See `level_atom` (crate-private) for the full mapping.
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
///   or `{error, _}` can also appear. These are preserved for completeness.
///
/// All of these map to `CoverClientError::NotCovered`; the survey caller skips
/// such modules rather than aborting the whole snapshot.
///
/// A `{badrpc, _}` that does NOT contain a badarg EXIT (e.g. `{badrpc,
/// nodedown}`) remains `UnexpectedReply` -- do not blanket-map all `badrpc`
/// to NotCovered, since that would hide genuine surprises.
///
/// Any other non-list reply is `UnexpectedReply`.
pub fn parse_get_coverage(
    mode: CoverageMode,
    module: Atom,
    reply: Term,
    snapshot: &mut CoverageSnapshot,
) -> Result<(), CoverClientError> {
    // Fast path: bare proper list (the normal OTP reply).
    if matches!(reply, Term::Nil | Term::List { .. }) {
        let mod_cov = decode_coverage_list(mode, module, &reply)?;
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
            // {badrpc, <something-else>} -- not a not-covered signal.
            return Err(CoverClientError::UnexpectedReply {
                context: "code:get_coverage/2",
                term: shape,
            });
        }

        // Direct-call path: {'EXIT', _} or {error, _}.
        // These can arise when calling get_coverage/2 directly (not via
        // rpc:call), e.g. from test helpers or direct-MFA callers.
        let is_exit = matches!(&elems[0], Term::Atom(a) if a.as_str() == "EXIT");
        let is_error = matches!(&elems[0], Term::Atom(a) if a.as_str() == "error");
        if is_exit || is_error {
            return Err(CoverClientError::NotCovered { module });
        }
    }

    Err(CoverClientError::UnexpectedReply {
        context: "code:get_coverage/2",
        term: shape,
    })
}

/// Returns `true` if `term` matches `{'EXIT', {badarg, _}}` -- the inner
/// wrapper that rex places inside `{badrpc, ...}` when a remote call raises
/// badarg.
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
    // Inner: {badarg, _} (or just the atom `badarg`)
    match &elems[1] {
        Term::Atom(a) if a.as_str() == "badarg" => true,
        Term::Tuple(inner) if !inner.is_empty() => {
            matches!(&inner[0], Term::Atom(a) if a.as_str() == "badarg")
        }
        _ => false,
    }
}

/// Decode the bare coverage list returned by `code:get_coverage/2` into a
/// [`ModuleCoverage`].
///
/// OTP returns a bare proper list of `{Key, Value}` tuples (NOT wrapped in
/// `{ok, ...}`). Key/value shapes depend on the active level:
///
/// - Function level (`Function` / `FunctionCounters` mode):
///   `{{FName :: atom(), Arity :: integer()}, V}` where V is a boolean atom
///   (`true` / `false`) for `Function` mode or an integer count for
///   `FunctionCounters` mode. OTP reports function-level granularity; there
///   is no per-clause breakdown. The decoded value lands on
///   `FunctionCoverage::{hit, call_count}` (with `clauses` empty) so the
///   model carries the same shape OTP emits, with no fabricated clause
///   dimension.
/// - Line level (`Line` / `LineCounters` mode):
///   `{Line :: integer(), V}` where V is a boolean or integer count. The line
///   key is a bare integer, NOT `{FName, Arity, Line}`. OTP line coverage is
///   not function-keyed; we collect all `LineCoverage` items under a single
///   placeholder `FunctionCoverage` (function = module atom, arity = 0) so
///   the existing `ModuleCoverage` shape can hold them without structural
///   changes.
fn decode_coverage_list(
    mode: CoverageMode,
    module: Atom,
    list_term: &Term,
) -> Result<ModuleCoverage, CoverClientError> {
    let items = collect_list(list_term).ok_or_else(|| CoverClientError::UnexpectedReply {
        context: "code:get_coverage/2 list",
        term: erly_etf::describe_term(list_term),
    })?;

    match mode {
        CoverageMode::Function | CoverageMode::FunctionCounters => {
            // Each item: {{FName, Arity}, V}  where V = boolean | integer.
            // OTP reports per-function (no clause dimension), so the data
            // lands on `FunctionCoverage::{hit, call_count}` and `clauses`
            // stays empty.
            let mut functions: Vec<FunctionCoverage> = Vec::new();
            for item in &items {
                let Term::Tuple(kv) = item else {
                    return Err(CoverClientError::UnexpectedReply {
                        context: "code:get_coverage/2 function item",
                        term: erly_etf::describe_term(item),
                    });
                };
                if kv.len() != 2 {
                    return Err(CoverClientError::UnexpectedReply {
                        context: "code:get_coverage/2 function item arity",
                        term: erly_etf::describe_term(item),
                    });
                }
                let (function, arity) = decode_fa_key(&kv[0])?;
                let (hit, call_count) = decode_bool_or_count(&kv[1], mode)?;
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
                // `<module>.erl` path when `file` is `None`. A consumer that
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
            // shape can hold them.
            let mut line_coverage: Vec<LineCoverage> = Vec::new();
            for item in &items {
                let Term::Tuple(kv) = item else {
                    return Err(CoverClientError::UnexpectedReply {
                        context: "code:get_coverage/2 line item",
                        term: erly_etf::describe_term(item),
                    });
                };
                if kv.len() != 2 {
                    return Err(CoverClientError::UnexpectedReply {
                        context: "code:get_coverage/2 line item arity",
                        term: erly_etf::describe_term(item),
                    });
                }
                let line = decode_arity(&kv[0])?;
                let (hit, call_count) = decode_bool_or_count(&kv[1], mode)?;
                line_coverage.push(LineCoverage {
                    line,
                    hit,
                    call_count,
                });
            }
            // Single placeholder function holds all line hits for this module.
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
            // Branch is form-patch only; unreachable on the native path
            // because path selection blocks it before we get here.
            unreachable!(
                "Branch mode is form-patch only; path selection gates it before \
                 decode_coverage_list is reached on the native path"
            )
        }
    }
}

fn decode_fa_key(key: &Term) -> Result<(Atom, u32), CoverClientError> {
    let Term::Tuple(elems) = key else {
        return Err(CoverClientError::UnexpectedReply {
            context: "code:get_coverage/2 FA key",
            term: erly_etf::describe_term(key),
        });
    };
    if elems.len() != 2 {
        return Err(CoverClientError::UnexpectedReply {
            context: "code:get_coverage/2 FA key arity",
            term: erly_etf::describe_term(key),
        });
    }
    let fname = decode_atom(&elems[0])?;
    let arity = decode_arity(&elems[1])?;
    Ok((fname, arity))
}

fn decode_atom(t: &Term) -> Result<Atom, CoverClientError> {
    match t {
        Term::Atom(a) => Ok(a.clone()),
        _ => Err(CoverClientError::UnexpectedReply {
            context: "code:get_coverage/2 atom key",
            term: erly_etf::describe_term(t),
        }),
    }
}

fn decode_arity(t: &Term) -> Result<u32, CoverClientError> {
    term_to_u64(t)
        .map(|v| v as u32)
        .ok_or_else(|| CoverClientError::UnexpectedReply {
            context: "code:get_coverage/2 arity/line integer",
            term: erly_etf::describe_term(t),
        })
}

/// Decode a coverage value term: `true` / `false` boolean atom (Function /
/// Line mode) or an integer count (FunctionCounters / LineCounters mode).
///
/// Returns `(hit, call_count)` where `call_count` is `Some(n)` for counter
/// modes and `None` for boolean modes.
fn decode_bool_or_count(
    t: &Term,
    mode: CoverageMode,
) -> Result<(bool, Option<u64>), CoverClientError> {
    match mode {
        CoverageMode::Function | CoverageMode::Line => {
            // OTP returns `true` or `false` atoms.
            match t {
                Term::Atom(a) if a.as_str() == "true" => Ok((true, None)),
                Term::Atom(a) if a.as_str() == "false" => Ok((false, None)),
                _ => Err(CoverClientError::UnexpectedReply {
                    context: "code:get_coverage/2 boolean value",
                    term: erly_etf::describe_term(t),
                }),
            }
        }
        CoverageMode::FunctionCounters | CoverageMode::LineCounters => {
            // OTP returns an integer call count.
            let count = term_to_u64(t).ok_or_else(|| CoverClientError::UnexpectedReply {
                context: "code:get_coverage/2 integer count",
                term: erly_etf::describe_term(t),
            })?;
            Ok((count > 0, Some(count)))
        }
        CoverageMode::Branch => unreachable!(
            "Branch mode is form-patch only; path selection gates it before \
             decode_bool_or_count is reached on the native path"
        ),
    }
}

/// Collect a proper or nil Erlang list term into a `Vec<Term>`.
/// Returns `None` for improper lists or non-list terms.
fn collect_list(t: &Term) -> Option<Vec<Term>> {
    match t {
        Term::Nil => Some(Vec::new()),
        Term::List { elements, tail } => {
            if matches!(tail.as_ref(), Term::Nil) {
                Some(elements.clone())
            } else {
                None
            }
        }
        _ => None,
    }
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
/// OTP returns `ok` on success, `{error, Reason}` on failure.
pub fn parse_reset_coverage(reply: Term) -> Result<(), CoverClientError> {
    match &reply {
        Term::Atom(a) if a.as_str() == "ok" => Ok(()),
        Term::Tuple(elems) if elems.len() == 2 => {
            if matches!(&elems[0], Term::Atom(a) if a.as_str() == "error") {
                let reason = format!("{:?}", erly_etf::describe_term(&elems[1]));
                Err(CoverClientError::ResetFailed { reason })
            } else {
                Err(CoverClientError::UnexpectedReply {
                    context: "code:reset_coverage/1",
                    term: erly_etf::describe_term(&reply),
                })
            }
        }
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
    use crate::types::CoverPath;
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
    fn coverage_support_undef_means_no_native_coverage() {
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("badrpc")),
            Term::Tuple(vec![
                Term::Atom(Atom::known("EXIT")),
                Term::Tuple(vec![Term::Atom(Atom::known("undef")), Term::Nil]),
            ]),
        ]);
        assert!(!parse_coverage_support(reply).unwrap());
    }

    #[test]
    fn coverage_support_other_badrpc_is_unexpected() {
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("badrpc")),
            Term::Tuple(vec![
                Term::Atom(Atom::known("EXIT")),
                Term::Atom(Atom::known("badarg")),
            ]),
        ]);
        assert!(matches!(
            parse_coverage_support(reply),
            Err(CoverClientError::UnexpectedReply { .. })
        ));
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
    fn reset_coverage_ok() {
        let reply = Term::Atom(Atom::known("ok"));
        assert!(parse_reset_coverage(reply).is_ok());
    }

    #[test]
    fn reset_coverage_error() {
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("error")),
            Term::Atom(Atom::known("not_supported")),
        ]);
        assert!(matches!(
            parse_reset_coverage(reply),
            Err(CoverClientError::ResetFailed { .. })
        ));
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
            at: std::time::Instant::now(),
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
    fn get_coverage_badrpc_other_is_unexpected_reply() {
        // {badrpc, nodedown} -- NOT a not-covered signal; should stay UnexpectedReply.
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("badrpc")),
            Term::Atom(Atom::known("nodedown")),
        ]);
        let mut snap = CoverageSnapshot {
            modules: Vec::new(),
            mode: CoverageMode::Function,
            path_used: CoverPath::Native,
            at: std::time::Instant::now(),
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
            at: std::time::Instant::now(),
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
    fn get_coverage_error_tuple_reply_is_not_covered() {
        // {error, _} -- module not supported / not instrumented.
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("error")),
            Term::Atom(Atom::known("not_supported")),
        ]);
        let mut snap = CoverageSnapshot {
            modules: Vec::new(),
            mode: CoverageMode::Function,
            path_used: CoverPath::Native,
            at: std::time::Instant::now(),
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
            at: std::time::Instant::now(),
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
            at: std::time::Instant::now(),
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
            at: std::time::Instant::now(),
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
}
