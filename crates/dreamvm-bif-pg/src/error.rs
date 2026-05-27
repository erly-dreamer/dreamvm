//! Error type for `dreamvm-bif-pg`.

use dreamvm_error::Exception;
use erly_pg_tokio::PgClientError;

/// Errors returned by the pg BIF dispatch layer.
#[derive(Debug, thiserror::Error)]
pub enum PgBifError {
    /// The `Scope` argument was not an atom.
    #[error("pg BIF scope argument must be an atom (got non-atom term)")]
    ScopeNotAtom,

    /// The `Group` argument contained a term shape not supported by the
    /// minimal group-term converter at v0.4.
    #[error("pg BIF group argument contains unsupported term shape: {0}")]
    UnsupportedGroupShape(&'static str),

    /// Atom table capacity exceeded while interning a result atom.
    #[error("atom table capacity exceeded during pg BIF result conversion")]
    AtomTableFull,

    /// The underlying pg client returned an error.
    #[error("pg client error: {0}")]
    Client(#[from] PgClientError),
}

impl PgBifError {
    /// Convert this error to a BEAM `Exception`.
    ///
    /// - Argument shape errors (`ScopeNotAtom`, `UnsupportedGroupShape`) map
    ///   to `error:badarg` per OTP `pg.erl` arg-validation behaviour.
    /// - Client errors (RPC failures, node-down) map to `error:{pg_error, Reason}`
    ///   to let the caller distinguish network failures from programming mistakes.
    ///   The `pg_error` tag is not an OTP atom; it is a DREAM extension for
    ///   cross-boundary error plumbing at v0.4.
    pub fn into_exception(self) -> Exception {
        use dreamvm_term::{Repr, Term};
        use std::sync::OnceLock;

        match self {
            Self::ScopeNotAtom | Self::UnsupportedGroupShape(_) => Exception::badarg_no_interner(),
            Self::AtomTableFull => Exception::badarg_no_interner(),
            Self::Client(e) => {
                // Build `{pg_error, <<"message">>}` and raise `error:`.
                static PG_ERROR_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
                let tag_atom = PG_ERROR_ATOM
                    .get_or_init(|| {
                        erly_symbols::Atom::from_utf8(b"pg_error")
                            .expect("pg_error is a valid ASCII atom")
                    })
                    .clone();
                let tag = Term::atom(tag_atom);
                let msg = Term(Repr::Binary(e.to_string().into_bytes()));
                let reason = Term(Repr::Tuple(vec![tag, msg]));
                Exception::error(reason)
            }
        }
    }
}
