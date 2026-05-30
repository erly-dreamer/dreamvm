//! `'$gen_call'` envelope handling.
//!
//! The `GenCallEnvelope` and `GenCallTag` value types (and their
//! `try_from_term` decoder) were lifted into `erly-node-substrate` (ADR 0034,
//! Open Question 1) so a single canonical definition serves the
//! `NodeSubstrate` trait and every implementor. They are re-exported here so
//! existing consumer import paths (`erly_node_blocking::GenCallEnvelope`,
//! `erly_node_blocking::GenCallTag`) keep working unchanged.
//!
//! The node-internal `system`-message tag decoder and the `alias` atom helper
//! stay here: they are node implementation details, not part of the substrate
//! contract.

use erly_etf::Term;
use erly_symbols::Atom;

pub use erly_node_substrate::{GenCallEnvelope, GenCallTag};

/// Decode a gen_call / sys tag for use by node.rs's system-message decoder.
///
/// `node.rs` decodes `{system, {FromPid, Tag}, Request}` envelopes where `Tag`
/// has the same shape as a gen_call tag: a bare `Reference` (local path) or the
/// improper list `[alias | Mref]` (remote path, OTP 24+).
pub(crate) fn decode_gen_call_tag_pub(tag: &Term) -> Option<GenCallTag> {
    match tag {
        Term::Reference(r) => Some(GenCallTag::Mref(r.clone())),
        Term::List { elements, tail } => {
            // Shape: [alias | Mref] -- exactly one element in the list body,
            // with an improper tail that is the Mref.
            if elements.len() != 1 {
                return None;
            }
            let head_is_alias = match &elements[0] {
                Term::Atom(a) => a.as_str() == "alias",
                _ => false,
            };
            if !head_is_alias {
                return None;
            }
            match tail.as_ref() {
                Term::Reference(r) => Some(GenCallTag::Alias(r.clone())),
                _ => None,
            }
        }
        _ => None,
    }
}

// Expose the `known_atom` helper we need for building the alias term without
// allocating a new Atom each time.
pub(crate) fn alias_atom() -> Atom {
    Atom::from_utf8(b"alias").expect("alias is valid UTF-8")
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_symbols::{Pid, Ref};

    fn test_pid() -> Pid {
        let node = Atom::from_utf8(b"test@host").unwrap();
        Pid::new(node, 1, 0, 1)
    }

    fn test_ref() -> Ref {
        let node = Atom::from_utf8(b"test@host").unwrap();
        Ref::new(node, 1, &[1, 0, 0]).unwrap()
    }

    #[test]
    fn decode_bare_mref_tag() {
        let mref = test_ref();
        assert!(matches!(
            decode_gen_call_tag_pub(&Term::Reference(mref.clone())),
            Some(GenCallTag::Mref(r)) if r == mref
        ));
    }

    #[test]
    fn decode_alias_cons_cell_tag() {
        let mref = test_ref();
        let alias_tag = Term::List {
            elements: vec![Term::Atom(alias_atom())],
            tail: Box::new(Term::Reference(mref.clone())),
        };
        assert!(matches!(
            decode_gen_call_tag_pub(&alias_tag),
            Some(GenCallTag::Alias(r)) if r == mref
        ));
    }

    #[test]
    fn envelope_round_trips_through_substrate_decoder() {
        let pid = test_pid();
        let mref = test_ref();
        let term = Term::Tuple(vec![
            Term::Atom(Atom::from_utf8(b"$gen_call").unwrap()),
            Term::Tuple(vec![Term::Pid(pid.clone()), Term::Reference(mref.clone())]),
            Term::Atom(Atom::from_utf8(b"hello").unwrap()),
        ]);
        let env = GenCallEnvelope::try_from_term(&term).unwrap();
        assert_eq!(env.from_pid, pid);
        assert!(matches!(env.tag, GenCallTag::Mref(r) if r == mref));
    }
}
