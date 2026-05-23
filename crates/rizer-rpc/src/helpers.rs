//! Shared helpers for BIF-codec crates built on top of the RPC layer.

use rizer_etf::Term;

// ---------------------------------------------------------------------------
// is_badrpc
// ---------------------------------------------------------------------------

/// Detect the standard `{badrpc, Reason}` envelope OTP's `rpc.erl` wraps
/// remote crashes, nodedown, and undef failures in.
///
/// Returns `Some(&reason)` when `term` is a 2-tuple whose first element is
/// the atom `badrpc`; `None` in all other cases.
///
/// Reference: `lib/kernel/src/rpc.erl` `execute_call/3` (lines 306-323) and
/// `rpcify_exception/1` (lines 550-563). These are the two sites that produce
/// `{badrpc, Reason}` on the callee side; every `rpc:call` result can carry
/// this envelope.
///
/// # Examples
///
/// ```
/// use rizer_etf::Term;
/// use rizer_symbols::Atom;
/// use rizer_rpc::is_badrpc;
///
/// // {badrpc, nodedown}
/// let nodedown = Term::Atom(Atom::from_utf8(b"nodedown").unwrap());
/// let t = Term::Tuple(vec![
///     Term::Atom(Atom::from_utf8(b"badrpc").unwrap()),
///     nodedown.clone(),
/// ]);
/// assert_eq!(is_badrpc(&t), Some(&nodedown));
///
/// // {ok, result} -- not a badrpc
/// let ok = Term::Atom(Atom::from_utf8(b"ok").unwrap());
/// let reply = Term::Tuple(vec![ok, Term::Nil]);
/// assert!(is_badrpc(&reply).is_none());
/// ```
pub fn is_badrpc(term: &Term) -> Option<&Term> {
    let Term::Tuple(elems) = term else {
        return None;
    };
    if elems.len() != 2 {
        return None;
    }
    let Term::Atom(tag) = &elems[0] else {
        return None;
    };
    if tag.as_str() != "badrpc" {
        return None;
    }
    Some(&elems[1])
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rizer_symbols::Atom;

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).unwrap()
    }

    fn atom_term(s: &str) -> Term {
        Term::Atom(atom(s))
    }

    #[test]
    fn is_badrpc_extracts_reason_atom() {
        let reason = atom_term("nodedown");
        let t = Term::Tuple(vec![atom_term("badrpc"), reason.clone()]);
        assert_eq!(is_badrpc(&t), Some(&reason));
    }

    #[test]
    fn is_badrpc_extracts_reason_tuple() {
        // {badrpc, {'EXIT', system_limit}}
        let inner = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
        let t = Term::Tuple(vec![atom_term("badrpc"), inner.clone()]);
        assert_eq!(is_badrpc(&t), Some(&inner));
    }

    #[test]
    fn is_badrpc_rejects_non_tuple() {
        assert!(is_badrpc(&atom_term("badrpc")).is_none());
        assert!(is_badrpc(&Term::SmallInteger(7)).is_none());
        assert!(is_badrpc(&Term::Nil).is_none());
    }

    #[test]
    fn is_badrpc_rejects_wrong_arity() {
        // 1-tuple: {badrpc}
        let single = Term::Tuple(vec![atom_term("badrpc")]);
        assert!(is_badrpc(&single).is_none());
        // 3-tuple: {badrpc, reason, extra}
        let triple = Term::Tuple(vec![atom_term("badrpc"), Term::Nil, Term::Nil]);
        assert!(is_badrpc(&triple).is_none());
    }

    #[test]
    fn is_badrpc_rejects_wrong_tag() {
        // {ok, anything} is not badrpc
        let t = Term::Tuple(vec![atom_term("ok"), atom_term("done")]);
        assert!(is_badrpc(&t).is_none());
    }

    #[test]
    fn is_badrpc_rejects_non_atom_tag() {
        // {7, anything} -- non-atom first element
        let t = Term::Tuple(vec![Term::SmallInteger(7), atom_term("done")]);
        assert!(is_badrpc(&t).is_none());
    }
}
