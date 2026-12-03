//! Shared helpers for BIF-codec crates built on top of the RPC layer.

use erly_etf::Term;

// ---------------------------------------------------------------------------
// is_badrpc
// ---------------------------------------------------------------------------

/// Detect the standard `{badrpc, Reason}` envelope OTP's `rpc.erl` wraps
/// remote crashes, nodedown, and undef failures in.
///
/// Returns `Some(&reason)` when `term` is a 2-tuple whose first element is
/// the atom `badrpc`; `None` in all other cases.
///
/// Reference: `lib/kernel/src/rpc.erl` -- `execute_call/3` (lines 305-323,
/// the `rex` worker's callee-side wrapper) and the caller-side `?RPCIFY`
/// macro with `rpcify_exception/2` (lines 540-561), both of which produce
/// `{badrpc, Reason}` reply terms.
///
/// # When to call
///
/// `{badrpc, _}` is produced by OTP's `rpc:call` on both sides -- by `rex`'s
/// worker on the callee, and by caller-side exception normalisation -- then
/// flows back through the dist transport as an ordinary reply term. The
/// check therefore belongs at the reply-decoding layer, AFTER the RPC has
/// completed successfully at the transport level:
///
/// ```ignore
/// let reply = self.0.run_rpc(...)?;        // transport-level errors propagate here
/// if let Some(reason) = is_badrpc(&reply) { // OTP-level remote failures land here
///     return Err(MyError::BadRpc { call, reason: Box::new(reason.clone()) });
/// }
/// // ... now safe to pattern-match on the success shape
/// ```
///
/// Transport-level errors (nodedown observed by the dist layer, adapter I/O
/// failure, RPC timeout) surface via the `?` on `run_rpc` and never reach
/// `is_badrpc`: they are produced before any reply term exists. The check
/// is purely for the "RPC completed and the reply is `{badrpc, _}`"
/// case, which is OTP's way of signalling a remote-side exception, undef,
/// system_limit, nodedown observed at the rex worker, caller-side
/// normalisation, etc.
///
/// Call `is_badrpc` BEFORE any pattern match on the reply's success shape.
/// A `{badrpc, _}` envelope is structurally a 2-tuple and will silently
/// pass through (or partially match) success-shape branches if unguarded.
///
/// # Examples
///
/// ```
/// use erly_etf::Term;
/// use erly_symbols::Atom;
/// use erly_dist::rpc::is_badrpc;
///
/// // {badrpc, nodedown}
/// let nodedown = Term::Atom(Atom::known("nodedown"));
/// let t = Term::Tuple(vec![
///     Term::Atom(Atom::known("badrpc")),
///     nodedown.clone(),
/// ]);
/// assert_eq!(is_badrpc(&t), Some(&nodedown));
///
/// // {ok, result}: not a badrpc
/// let reply = Term::Tuple(vec![Term::Atom(Atom::known("ok")), Term::Nil]);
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

/// Move the reason out of an owned `{badrpc, Reason}` reply.
///
/// This is the consuming companion to [`is_badrpc`]. On success the input
/// is mutated: the reason is moved out and the tuple is drained to the
/// 1-tuple `{badrpc}`. Returns `None` without modifying any term that is
/// not the exact OTP envelope shape. Decoders that own their reply should
/// prefer this helper when they retain the reason in an error, avoiding a
/// deep [`Term`] clone.
///
/// ```
/// use erly_etf::Term;
/// use erly_dist::rpc::take_badrpc_reason;
/// use erly_symbols::Atom;
///
/// let mut reply = Term::Tuple(vec![
///     Term::Atom(Atom::known("badrpc")),
///     Term::Atom(Atom::known("nodedown")),
/// ]);
/// let reason = take_badrpc_reason(&mut reply);
/// assert_eq!(reason, Some(Term::Atom(Atom::known("nodedown"))));
/// ```
pub fn take_badrpc_reason(term: &mut Term) -> Option<Term> {
    is_badrpc(term)?;
    let Term::Tuple(elements) = term else {
        unreachable!("is_badrpc validated a tuple");
    };
    elements.pop()
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_symbols::Atom;

    fn atom_term(s: &str) -> Term {
        Term::Atom(Atom::known(s))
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

    #[test]
    fn take_badrpc_reason_moves_nested_storage() {
        let payload = vec![1, 2, 3, 4];
        let payload_ptr = payload.as_ptr();
        let reason = Term::Tuple(vec![atom_term("EXIT"), Term::Binary(payload)]);
        let mut term = Term::Tuple(vec![atom_term("badrpc"), reason]);

        let reason = take_badrpc_reason(&mut term).expect("badrpc reason");
        let Term::Tuple(fields) = &reason else {
            panic!("expected tuple reason");
        };
        let Term::Binary(payload) = &fields[1] else {
            panic!("expected binary reason payload");
        };
        assert_eq!(payload.as_ptr(), payload_ptr);
    }

    #[test]
    fn take_badrpc_reason_preserves_non_envelopes() {
        let mut term = Term::Tuple(vec![atom_term("ok"), Term::Binary(vec![1, 2, 3])]);
        let expected = term.clone();

        assert_eq!(take_badrpc_reason(&mut term), None);
        assert_eq!(term, expected);
    }
}
