//! Low-level ETF `Term` destructuring helpers shared across submodules.
//!
//! Delegates to `erly-etf`'s canonical helpers where they exist
//! (`expect_atom`, `expect_bool`, `expect_nonneg_integer`, `expect_pid`).
//! Local helpers cover shapes `erly-etf` does not expose.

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

/// Move the reason out of an owned `{badrpc, Reason}` reply.
///
/// Every reply parser in this crate owns its term and keeps the reason, so
/// the consuming form is the only one the crate needs; there is no
/// borrowing `is_badrpc` delegate. Delegates to the canonical
/// `erly_dist::rpc::take_badrpc_reason`.
pub(crate) fn take_badrpc_reason(t: &mut Term) -> Option<Term> {
    erly_dist::rpc::take_badrpc_reason(t)
}

/// Extract a `badarg` exception from an OTP `rpc:call` failure reason.
///
/// OTP normally returns `{'EXIT', {badarg, Detail}}`, but the exception
/// reason may also be the bare atom in `{'EXIT', badarg}`. The returned
/// description is the detail term for the former and the `badarg` atom for
/// the latter.
pub(crate) fn extract_exit_badarg(reason: &Term) -> Option<erly_etf::TermDescription> {
    let outer = match reason {
        Term::Tuple(elements) if elements.len() == 2 => elements,
        _ => return None,
    };
    if !matches!(&outer[0], Term::Atom(atom) if atom.as_str() == "EXIT") {
        return None;
    }
    match &outer[1] {
        Term::Atom(atom) if atom.as_str() == "badarg" => Some(describe_term(&outer[1])),
        Term::Tuple(elements)
            if elements.len() == 2
                && matches!(&elements[0], Term::Atom(atom) if atom.as_str() == "badarg") =>
        {
            Some(describe_term(&elements[1]))
        }
        _ => None,
    }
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
    fn take_badrpc_reason_detects_envelope() {
        let mut t = Term::Tuple(vec![atom_t("badrpc"), atom_t("nodedown")]);
        let r = take_badrpc_reason(&mut t).expect("should match badrpc envelope");
        assert!(matches!(&r, Term::Atom(a) if a.as_str() == "nodedown"));
    }

    #[test]
    fn take_badrpc_reason_rejects_ok() {
        let mut t = Term::Tuple(vec![atom_t("ok"), atom_t("whatever")]);
        assert!(take_badrpc_reason(&mut t).is_none());
    }

    #[test]
    fn extract_exit_badarg_accepts_wrapped_detail() {
        let detail = Term::List {
            elements: vec![atom_t("stack_frame")],
            tail: Box::new(Term::Nil),
        };
        let reason = Term::Tuple(vec![
            atom_t("EXIT"),
            Term::Tuple(vec![atom_t("badarg"), detail]),
        ]);
        assert_eq!(
            extract_exit_badarg(&reason),
            Some(erly_etf::TermDescription::List { length: 1 })
        );
    }

    #[test]
    fn extract_exit_badarg_accepts_bare_reason() {
        let reason = Term::Tuple(vec![atom_t("EXIT"), atom_t("badarg")]);
        assert_eq!(
            extract_exit_badarg(&reason),
            Some(erly_etf::TermDescription::Atom("badarg".to_owned()))
        );
    }
}
