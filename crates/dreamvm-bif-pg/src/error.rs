//! Error type for `dreamvm-bif-pg`.

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};
use erly_pg_tokio::PgClientError;

/// Errors returned by the pg BIF dispatch layer.
#[derive(Debug, thiserror::Error)]
pub enum PgBifError {
    /// The `Scope` argument was not an atom.
    #[error("pg BIF scope argument must be an atom (got non-atom term)")]
    ScopeNotAtom,

    /// The `Scope` argument to `which_groups/1` was not an atom.
    ///
    /// `pg:which_groups/1` carries a `when is_atom(Scope)` clause guard
    /// (`lib/kernel/src/pg.erl` line 412), so a non-atom Scope fails the
    /// guard and raises `error:function_clause` -- not `error:badarg`.
    /// `get_members/2` and `get_local_members/2` have no such guard, so
    /// they handle a non-atom Scope differently (see `bif_get_members`).
    #[error("pg:which_groups/1 scope argument must be an atom (function_clause)")]
    ScopeNotAtomFunctionClause,

    /// The `Group` argument contained a term shape not supported by the
    /// minimal group-term converter at v0.4.
    #[error("pg BIF group argument contains unsupported term shape: {0}")]
    UnsupportedGroupShape(&'static str),

    /// Atom table capacity exceeded while interning a result atom.
    #[error("atom table capacity exceeded during pg BIF result conversion")]
    AtomTableFull,

    /// The `PidOrPids` argument to `join/3` / `leave/3` was neither a pid nor a
    /// list -- it missed the `join/3` / `leave/3` head guard
    /// `when is_pid(PidOrPids); is_list(PidOrPids)`.
    ///
    /// OTP raises `error:function_clause` (no clause head matched), NOT
    /// `error:badarg`: a bare atom / integer / tuple in the pid position never
    /// reaches `ensure_local/1` (`pg.erl::join/3` line 236, `leave/3` line 260).
    #[error("pg:join/3 / leave/3 PidOrPids argument missed the head guard (function_clause)")]
    PidOrPidsGuardMiss,

    /// A `pid() | [pid()]` argument carried a non-pid element (or improper-list
    /// tail), or named a non-local pid. OTP's `ensure_local/1` rejects it with
    /// `error:{nolocal, Bad}` where `Bad` is the offending element.
    ///
    /// This covers two OTP `ensure_local/1` paths
    /// (`pg.erl::ensure_local/1` lines 657-668):
    /// - a list element that is not a node-local pid -> `{nolocal, Element}`;
    /// - a bare non-local pid -> `{nolocal, Pid}`.
    ///
    /// Carries the offending DREAM term so the exception reproduces OTP's
    /// `{nolocal, Bad}` tuple faithfully.
    #[error("pg:join/3 / leave/3 argument is not a node-local pid (nolocal)")]
    NotLocal(Term),

    /// A `pid()` argument (to a context that wants a single pid) was not a pid.
    ///
    /// Retained for the single-pid extractor used outside `join`/`leave`. Maps
    /// to `error:badarg`.
    #[error("pg BIF pid argument must be a pid")]
    NotAPid,

    /// A `reference()` argument (to `demonitor/2`) was not a reference.
    ///
    /// OTP `pg:demonitor(Scope, Ref)` expects a monitor ref; a non-ref raises
    /// `error:badarg`.
    #[error("pg BIF reference argument must be a reference")]
    NotARef,

    /// The host-side pg scope server reported an infra error (host gone, or a
    /// failure with no OTP `pg` counterpart) or is otherwise unavailable.
    /// Carries the host's message. (Locality rejections are surfaced as
    /// [`Self::NotLocal`], not here.)
    #[error("pg host error: {0}")]
    Host(String),

    /// The underlying pg client returned an error.
    #[error("pg client error: {0}")]
    Client(#[from] PgClientError),
}

impl PgBifError {
    /// Convert this error to a BEAM `Exception`.
    ///
    /// - Argument shape errors (`ScopeNotAtom`, `UnsupportedGroupShape`) map
    ///   to `error:badarg` per OTP `pg.erl` arg-validation behaviour.
    /// - `ScopeNotAtomFunctionClause` and `PidOrPidsGuardMiss` map to
    ///   `error:function_clause`, matching the `when is_atom(Scope)` clause-guard
    ///   miss in `pg:which_groups/1` (`lib/kernel/src/pg.erl` line 412) and the
    ///   `when is_pid(PidOrPids); is_list(PidOrPids)` head-guard miss in
    ///   `join/3` / `leave/3` (lines 236, 260) respectively.
    /// - `NotLocal(Bad)` maps to `error:{nolocal, Bad}`, matching
    ///   `ensure_local/1`'s `erlang:error({nolocal, Bad})`
    ///   (`lib/kernel/src/pg.erl` lines 657-668).
    /// - Client errors (RPC failures, node-down) map to `error:{pg_error, Reason}`
    ///   to let the caller distinguish network failures from programming mistakes,
    ///   EXCEPT the `{badrpc, {'EXIT', {badarg, _}}}` envelope that a stopped or
    ///   unknown scope produces: that re-raises `error:badarg` to match OTP.
    ///   `pg:which_groups/1` calls `ets:match` with no `try`/`catch`
    ///   (`lib/kernel/src/pg.erl` lines 412-413), so a missing ETS table raises
    ///   `error:badarg` straight to the caller. The `pg_error` tag is not an OTP
    ///   atom; it is a DREAM extension for genuine connection failures
    ///   (node-down, timeout) that have no OTP counterpart.
    pub fn into_exception(self) -> Exception {
        match self {
            Self::ScopeNotAtom | Self::UnsupportedGroupShape(_) => Exception::badarg_no_interner(),
            Self::ScopeNotAtomFunctionClause | Self::PidOrPidsGuardMiss => {
                Exception::function_clause_no_interner()
            }
            Self::AtomTableFull => Exception::badarg_no_interner(),
            // A non-pid / non-list element or a non-local pid handed to
            // `join/3` / `leave/3` is rejected by `ensure_local/1` with
            // `error:{nolocal, Bad}` (`pg.erl::ensure_local/1` lines 657-668).
            Self::NotLocal(bad) => nolocal_exception(bad),
            // A non-ref argument to `demonitor/2` fails the ref shape and
            // raises `error:badarg` (`pg:demonitor/2`).
            Self::NotAPid | Self::NotARef => Exception::badarg_no_interner(),
            // Any host failure other than a locality rejection (host gone,
            // etc.) is an infra fault with no OTP counterpart, so it surfaces
            // as the DREAM-extension `{pg_error, <<msg>>}` tuple.
            Self::Host(msg) => pg_error_exception(&msg),
            Self::Client(e) => {
                // A stopped/unknown scope surfaces as
                // `{badrpc, {'EXIT', {badarg, _}}}` from the C BEAM sidecar
                // because `ets:match` raises `error:badarg` with no `try`/`catch`
                // in `pg:which_groups/1`. Unwrap that to `error:badarg` so DREAM
                // matches OTP's exception reason, rather than wrapping it in the
                // DREAM-specific `{pg_error, _}` tuple.
                if let PgClientError::BadRpc { reason, .. } = &e
                    && rpc_exit_reason_is_badarg(reason)
                {
                    return Exception::badarg_no_interner();
                }
                // Genuine connection failure (node-down, timeout, bad reply):
                // build `{pg_error, <<"message">>}` and raise `error:`. This is
                // a documented DREAM extension; OTP's local-only `pg` has no
                // network error path.
                pg_error_exception(&e.to_string())
            }
        }
    }
}

/// Build the OTP `error:{nolocal, Bad}` exception for a non-local pid (or a
/// non-pid list element) handed to `join/3` / `leave/3`.
///
/// OTP source: `lib/kernel/src/pg.erl` `ensure_local/1` lines 657-668 --
/// `erlang:error({nolocal, Bad})`.
fn nolocal_exception(bad: Term) -> Exception {
    use std::sync::OnceLock;

    static NOLOCAL_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let tag_atom = NOLOCAL_ATOM
        .get_or_init(|| {
            erly_symbols::Atom::from_utf8(b"nolocal").expect("nolocal is a valid ASCII atom")
        })
        .clone();
    let tag = Term::atom(tag_atom);
    Exception::error(Term(Repr::Tuple(vec![tag, bad])))
}

/// Build the DREAM-extension `error:{pg_error, <<msg>>}` exception for a
/// genuine infra failure that has no OTP `pg` counterpart (node-down, timeout,
/// host gone). `pg_error` is not an OTP atom.
fn pg_error_exception(msg: &str) -> Exception {
    use std::sync::OnceLock;

    static PG_ERROR_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let tag_atom = PG_ERROR_ATOM
        .get_or_init(|| {
            erly_symbols::Atom::from_utf8(b"pg_error").expect("pg_error is a valid ASCII atom")
        })
        .clone();
    let tag = Term::atom(tag_atom);
    let msg = Term(Repr::Binary(msg.as_bytes().to_vec()));
    Exception::error(Term(Repr::Tuple(vec![tag, msg])))
}

/// True if a `{badrpc, Reason}` reason term is the `{'EXIT', {badarg, _}}`
/// (or bare `{'EXIT', badarg}`) shape that an unknown/stopped pg scope
/// produces on the C BEAM side.
///
/// `pg:which_groups/1` calls `ets:match` directly; a missing ETS table
/// raises `error:badarg`, which `rpc:call` wraps as
/// `{badrpc, {'EXIT', {badarg, Stacktrace}}}` (`rpc.erl` execute_call/3).
/// The `reason` term passed here is the contents after `badrpc`, i.e.
/// `{'EXIT', {badarg, _}}`.
///
/// Exposed as `pub` so `dispatch.rs` can reuse it when encoding client errors
/// as plain terms for the K1 trap result.
pub fn rpc_exit_reason_is_badarg_pub(reason: &erly_etf::Term) -> bool {
    rpc_exit_reason_is_badarg(reason)
}

fn rpc_exit_reason_is_badarg(reason: &erly_etf::Term) -> bool {
    use erly_etf::Term as EtfTerm;

    // Expect {'EXIT', Inner}.
    let EtfTerm::Tuple(outer) = reason else {
        return false;
    };
    if outer.len() != 2 {
        return false;
    }
    let EtfTerm::Atom(exit_tag) = &outer[0] else {
        return false;
    };
    if exit_tag.as_str() != "EXIT" {
        return false;
    }
    match &outer[1] {
        // {badarg, Stacktrace} -- the common shape with a captured trace.
        EtfTerm::Tuple(inner) if inner.len() == 2 => {
            matches!(&inner[0], EtfTerm::Atom(a) if a.as_str() == "badarg")
        }
        // Bare `badarg` atom, defensively.
        EtfTerm::Atom(a) => a.as_str() == "badarg",
        _ => false,
    }
}
