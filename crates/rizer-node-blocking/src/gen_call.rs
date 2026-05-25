use rizer_etf::Term;
use rizer_symbols::{Atom, Pid, Ref};

/// A decoded `'$gen_call'` envelope as it arrives in a `Mailbox` for a
/// named process.
///
/// Wire shape per `gen.erl:240-282`:
/// `{'$gen_call', {FromPid, Tag}, Request}` where `Tag` is either a bare
/// monitor `Reference` (local path) or `[alias | Mref]` (remote path, OTP 24+).
#[derive(Debug, Clone)]
pub struct GenCallEnvelope {
    /// The caller's pid.
    pub from_pid: Pid,
    /// The reply tag (monitor ref or alias ref).
    pub tag: GenCallTag,
    /// The request payload term.
    pub request: Term,
}

/// The tag embedded in a `'$gen_call'` envelope.
#[derive(Debug, Clone)]
pub enum GenCallTag {
    /// Local path: bare monitor reference.
    Mref(Ref),
    /// Remote path (OTP 24+): `[alias | Mref]` cons cell. Reply routes via
    /// `DOP_ALIAS_SEND` so it survives a timed-out monitor.
    Alias(Ref),
}

impl GenCallEnvelope {
    /// Attempt to decode a term as a `'$gen_call'` envelope. Returns `None`
    /// if the shape does not match.
    ///
    /// Recognised shapes (per `gen.erl:240-282`):
    ///
    /// - `{'$gen_call', {FromPid, Mref}, Request}` -- bare monitor ref (local)
    /// - `{'$gen_call', {FromPid, [alias | Mref]}, Request}` -- alias cons cell
    pub fn try_from_term(term: &Term) -> Option<GenCallEnvelope> {
        let elements = match term {
            Term::Tuple(e) if e.len() == 3 => e,
            _ => return None,
        };

        // First element must be the atom '$gen_call'.
        match &elements[0] {
            Term::Atom(a) if a.as_str() == "$gen_call" => {}
            _ => return None,
        }

        // Second element: {FromPid, Tag}
        let from_tag = match &elements[1] {
            Term::Tuple(e) if e.len() == 2 => e,
            _ => return None,
        };

        let from_pid = match &from_tag[0] {
            Term::Pid(p) => p.clone(),
            _ => return None,
        };

        let tag = decode_gen_call_tag(&from_tag[1])?;
        let request = elements[2].clone();

        Some(GenCallEnvelope {
            from_pid,
            tag,
            request,
        })
    }
}

/// Decode a gen_call / sys tag for use by node.rs's system-message decoder.
///
/// Identical logic to `decode_gen_call_tag`; exposed as `pub(crate)` so
/// `node.rs` can decode `{system, {FromPid, Tag}, Request}` envelopes where
/// `Tag` has the same shape as a gen_call tag.
pub(crate) fn decode_gen_call_tag_pub(tag: &Term) -> Option<GenCallTag> {
    decode_gen_call_tag(tag)
}

/// Decode the `Tag` field of a `'$gen_call'` envelope.
///
/// Returns `Some(GenCallTag::Mref(r))` for a bare `Reference`, or
/// `Some(GenCallTag::Alias(r))` for the improper list `[alias | Mref]`.
fn decode_gen_call_tag(tag: &Term) -> Option<GenCallTag> {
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

    #[test]
    fn decode_alias_cons_cell_tag() {
        let pid = test_pid();
        let mref = test_ref();
        let alias_atom = Atom::from_utf8(b"alias").unwrap();
        // [alias | Mref] -- improper list
        let alias_tag = Term::List {
            elements: vec![Term::Atom(alias_atom)],
            tail: Box::new(Term::Reference(mref.clone())),
        };
        let term = Term::Tuple(vec![
            Term::Atom(Atom::from_utf8(b"$gen_call").unwrap()),
            Term::Tuple(vec![Term::Pid(pid.clone()), alias_tag]),
            Term::SmallInteger(42),
        ]);
        let env = GenCallEnvelope::try_from_term(&term).unwrap();
        assert_eq!(env.from_pid, pid);
        assert!(matches!(env.tag, GenCallTag::Alias(r) if r == mref));
    }

    #[test]
    fn non_gen_call_atom_returns_none() {
        let pid = test_pid();
        let mref = test_ref();
        let term = Term::Tuple(vec![
            Term::Atom(Atom::from_utf8(b"$gen_cast").unwrap()),
            Term::Tuple(vec![Term::Pid(pid), Term::Reference(mref)]),
            Term::Nil,
        ]);
        assert!(GenCallEnvelope::try_from_term(&term).is_none());
    }

    #[test]
    fn wrong_arity_tuple_returns_none() {
        let term = Term::Tuple(vec![Term::Atom(Atom::from_utf8(b"$gen_call").unwrap())]);
        assert!(GenCallEnvelope::try_from_term(&term).is_none());
    }

    #[test]
    fn improper_list_wrong_head_returns_none() {
        let pid = test_pid();
        let mref = test_ref();
        // [notAlias | Mref] -- head is not `alias`
        let bad_tag = Term::List {
            elements: vec![Term::Atom(Atom::from_utf8(b"notAlias").unwrap())],
            tail: Box::new(Term::Reference(mref)),
        };
        let term = Term::Tuple(vec![
            Term::Atom(Atom::from_utf8(b"$gen_call").unwrap()),
            Term::Tuple(vec![Term::Pid(pid), bad_tag]),
            Term::Nil,
        ]);
        assert!(GenCallEnvelope::try_from_term(&term).is_none());
    }
}
