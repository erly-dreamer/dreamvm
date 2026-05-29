//! Error type for `dreamvm-bif-pg`.

use dreamvm_error::Exception;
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

    /// A `pid()` argument (to `join/3` / `leave/3` / `monitor*`) was not a pid.
    ///
    /// OTP `pg:join/3` / `leave/3` validate the `PidOrPids` argument via
    /// `ensure_local/1`, which filters on `is_pid`; a non-pid raises
    /// `error:badarg` (`pg.erl::ensure_local/1`).
    #[error("pg BIF pid argument must be a pid (or list of pids)")]
    NotAPid,

    /// A `reference()` argument (to `demonitor/2`) was not a reference.
    ///
    /// OTP `pg:demonitor(Scope, Ref)` expects a monitor ref; a non-ref raises
    /// `error:badarg`.
    #[error("pg BIF reference argument must be a reference")]
    NotARef,

    /// The host-side pg scope server reported an error (e.g. a non-local pid)
    /// or is gone. Carries the host's message.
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
    /// - `ScopeNotAtomFunctionClause` maps to `error:function_clause`, matching
    ///   the `when is_atom(Scope)` clause-guard miss in `pg:which_groups/1`
    ///   (`lib/kernel/src/pg.erl` line 412).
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
            Self::ScopeNotAtomFunctionClause => Exception::function_clause_no_interner(),
            Self::AtomTableFull => Exception::badarg_no_interner(),
            // A non-pid / non-ref argument fails OTP's `is_pid` / ref guards
            // and raises `error:badarg` (`pg.erl::ensure_local/1`,
            // `pg:demonitor/2`).
            Self::NotAPid | Self::NotARef => Exception::badarg_no_interner(),
            // A non-local pid handed to `join/3` / `leave/3` is `error:badarg`
            // in OTP (`ensure_local/1` rejects it); any other host failure
            // (host gone, etc.) is an infra fault with no OTP counterpart, so it
            // surfaces as the DREAM-extension `{pg_error, <<msg>>}` tuple.
            Self::Host(msg) => {
                if msg.contains("local") {
                    return Exception::badarg_no_interner();
                }
                pg_error_exception(&msg)
            }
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

/// Build the DREAM-extension `error:{pg_error, <<msg>>}` exception for a
/// genuine infra failure that has no OTP `pg` counterpart (node-down, timeout,
/// host gone). `pg_error` is not an OTP atom.
fn pg_error_exception(msg: &str) -> Exception {
    use dreamvm_term::{Repr, Term};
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
