//! Error type for `dreamvm-bif-pg`.

use dreamvm_error::Exception;
use dreamvm_etf::EtfError;
use dreamvm_term::Term;
use erly_pg_tokio::PgClientError;

/// Errors returned by the pg BIF dispatch layer.
#[derive(Debug, thiserror::Error)]
pub enum PgBifError {
    /// The `Scope` argument was not an atom.
    #[error("pg BIF scope argument must be an atom (got non-atom term)")]
    ScopeNotAtom,

    /// The `Scope` argument to `which_groups/1` was not an atom.
    ///
    /// `pg:which_groups/1` carries a `when is_atom(Scope)` clause guard, so a
    /// non-atom Scope fails the guard and raises `error:function_clause` rather
    /// than `error:badarg`. `get_members/2` and `get_local_members/2` carry no
    /// such guard, so they handle a non-atom Scope differently (they return
    /// `[]`).
    #[error("pg:which_groups/1 scope argument must be an atom (function_clause)")]
    ScopeNotAtomFunctionClause,

    /// The `Group` argument carried a term shape the canonical DREAM-to-ETF
    /// converter cannot encode, or a group name returned by the scope did not
    /// decode back into a DREAM term.
    ///
    /// OTP's `-type group() :: term().` admits every term, so this is not an
    /// argument-validation rejection but the small set of DREAM values with no
    /// faithful ETF encoding: resources, the `NonValue` sentinel, binary match
    /// contexts, non-finite floats, and local funs whose closure lost its
    /// 16-byte module MD5 or its creator pid.
    #[error("pg BIF group term is not ETF-representable: {0}")]
    UnsupportedGroupShape(#[from] EtfError),

    /// A pid or reference returned by the pg scope failed identity
    /// classification against this VM's identity domain.
    ///
    /// A host-protocol fault, not a caller mistake: the scope answered with an
    /// identity whose node, creation, or id words this VM rejects.
    #[error("pg host returned an unclassifiable identity: {0}")]
    IdentityClassification(#[from] dreamvm_term::IdentityClassificationError),

    /// Atom table capacity exceeded while interning a result atom.
    #[error("atom table capacity exceeded during pg BIF result conversion")]
    AtomTableFull,

    /// The `PidOrPids` argument to `join/3` / `leave/3` was neither a pid nor a
    /// list: it missed the `join/3` / `leave/3` head guard
    /// `when is_pid(PidOrPids); is_list(PidOrPids)`.
    ///
    /// OTP raises `error:function_clause` (no clause head matched) rather than
    /// `error:badarg`: a bare atom, integer, or tuple in the pid position never
    /// reaches `ensure_local/1`.
    #[error("pg:join/3 / leave/3 PidOrPids argument missed the head guard (function_clause)")]
    PidOrPidsGuardMiss,

    /// A `pid() | [pid()]` argument carried a non-pid element (or an
    /// improper-list tail), or named a non-local pid. OTP's `ensure_local/1`
    /// rejects it with `error:{nolocal, Bad}` where `Bad` is the offending
    /// element.
    ///
    /// This covers both `ensure_local/1` rejection paths:
    /// - a list element that is not a node-local pid (reports `{nolocal,
    ///   Element}`);
    /// - a bare non-local pid (reports `{nolocal, Pid}`).
    ///
    /// Carries the offending DREAM term so the exception reproduces OTP's
    /// `{nolocal, Bad}` tuple.
    #[error("pg:join/3 / leave/3 argument is not a node-local pid (nolocal)")]
    NotLocal(Term),

    /// A `pid()` argument (to a context that wants a single pid) was not a pid.
    ///
    /// Used by the single-pid extractor outside the `join`/`leave` path. Maps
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
    /// - `ScopeNotAtom` maps to `error:badarg`, matching OTP `pg`
    ///   argument-validation behaviour.
    /// - `UnsupportedGroupShape` maps to `error:badarg` for the mutating BIFs.
    ///   The read-only BIFs never reach this conversion: they answer `[]` for
    ///   an unencodable group, matching OTP's guard-free `try`/`catch`.
    /// - `IdentityClassification` maps to `error:{pg_error, Reason}`: a scope
    ///   answering with an unclassifiable pid or reference is a host-protocol
    ///   fault, not a caller mistake.
    /// - `ScopeNotAtomFunctionClause` and `PidOrPidsGuardMiss` map to
    ///   `error:function_clause`, matching the `when is_atom(Scope)` clause
    ///   guard miss in `pg:which_groups/1` and the
    ///   `when is_pid(PidOrPids); is_list(PidOrPids)` head-guard miss in
    ///   `join/3` / `leave/3` respectively.
    /// - `NotLocal(Bad)` maps to `error:{nolocal, Bad}`, matching
    ///   `ensure_local/1`'s `erlang:error({nolocal, Bad})`.
    /// - Client errors (RPC failures, node-down) map to
    ///   `error:{pg_error, Reason}` so the caller can distinguish network
    ///   failures from programming mistakes, with one exception: the
    ///   `{badrpc, {'EXIT', {badarg, _}}}` envelope that a stopped or unknown
    ///   scope produces re-raises `error:badarg`. `pg:which_groups/1` calls
    ///   `ets:match` with no `try`/`catch`, so a missing ETS table raises
    ///   `error:badarg` straight to the caller. The `pg_error` tag is not an
    ///   OTP atom; it is a DREAM extension for connection failures (node-down,
    ///   timeout) that have no OTP counterpart.
    pub fn into_exception(self) -> Exception {
        match self {
            Self::ScopeNotAtom | Self::UnsupportedGroupShape(_) => Exception::badarg_no_interner(),
            Self::ScopeNotAtomFunctionClause | Self::PidOrPidsGuardMiss => {
                Exception::function_clause_no_interner()
            }
            Self::AtomTableFull => Exception::badarg_no_interner(),
            // The scope answered with an identity this VM cannot classify:
            // a host-protocol fault with no OTP `pg` counterpart, so it takes
            // the same DREAM-extension tuple as the other infra faults rather
            // than masquerading as a caller argument error.
            Self::IdentityClassification(ref error) => pg_error_exception(&error.to_string()),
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
/// non-pid list element) handed to `join/3` / `leave/3`, matching
/// `ensure_local/1`'s `erlang:error({nolocal, Bad})`.
fn nolocal_exception(bad: Term) -> Exception {
    use std::sync::OnceLock;

    static NOLOCAL_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let tag_atom = NOLOCAL_ATOM
        .get_or_init(|| {
            erly_symbols::Atom::from_utf8(b"nolocal").expect("nolocal is a valid ASCII atom")
        })
        .clone();
    let tag = Term::atom(tag_atom);
    Exception::error(Term::tuple(vec![tag, bad]))
}

/// Build the DREAM-extension `error:{pg_error, <<msg>>}` exception for an
/// infra failure that has no OTP `pg` counterpart (node-down, timeout,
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
    let msg = Term::binary(msg.as_bytes().to_vec());
    Exception::error(Term::tuple(vec![tag, msg]))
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
