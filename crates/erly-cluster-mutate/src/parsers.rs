//! Low-level ETF `Term` destructuring helpers shared across submodules.
//!
//! Delegates to `erly-etf`'s canonical helpers where they exist
//! (`expect_atom`, `expect_bool`, `expect_nonneg_integer`, `expect_pid`).
//! Local helpers cover shapes not yet in erly-etf's surface.

use erly_etf::Term;
use erly_symbols::Atom;

use crate::error::ReplyParseError;
pub(crate) use crate::error::describe_term;

// ---------------------------------------------------------------------------
// Delegating wrappers that map erly_etf::TermDescription -> our local error
// ---------------------------------------------------------------------------

/// Extract an `Atom` from a `Term::Atom`.
pub(crate) fn expect_atom(t: &Term, ctx: &'static str) -> Result<Atom, ReplyParseError> {
    erly_etf::expect_atom(t).map_err(|got| ReplyParseError::UnexpectedShape { context: ctx, got })
}

/// Extract a non-negative integer as `u64`.
pub(crate) fn expect_nonneg_integer(t: &Term, ctx: &'static str) -> Result<u64, ReplyParseError> {
    erly_etf::expect_nonneg_integer(t)
        .map_err(|got| ReplyParseError::UnexpectedShape { context: ctx, got })
}

/// Extract a boolean from atoms `true` or `false`.
pub(crate) fn expect_bool(t: &Term, ctx: &'static str) -> Result<bool, ReplyParseError> {
    erly_etf::expect_bool(t).map_err(|got| ReplyParseError::UnexpectedShape { context: ctx, got })
}

// ---------------------------------------------------------------------------
// badrpc detector
// ---------------------------------------------------------------------------

/// Check if a reply term is `{badrpc, Reason}` and return the reason.
///
/// Delegates to the canonical `erly_rpc::is_badrpc`.
pub(crate) fn is_badrpc(t: &Term) -> Option<&Term> {
    erly_rpc::is_badrpc(t)
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn atom_t(s: &str) -> Term {
        Term::Atom(s.parse().unwrap())
    }

    #[test]
    fn is_badrpc_detects_envelope() {
        let t = Term::Tuple(vec![atom_t("badrpc"), atom_t("nodedown")]);
        let r = is_badrpc(&t).expect("should match badrpc envelope");
        assert!(matches!(r, Term::Atom(a) if a.as_str() == "nodedown"));
    }

    #[test]
    fn is_badrpc_rejects_ok() {
        let t = Term::Tuple(vec![atom_t("ok"), atom_t("whatever")]);
        assert!(is_badrpc(&t).is_none());
    }
}
