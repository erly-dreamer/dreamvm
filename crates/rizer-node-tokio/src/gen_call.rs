//! gen:call envelope decoding.
//!
//! Mirrors `rizer-node-blocking`'s `gen_call.rs` for the tokio variant.
//! The codec is identical; only the import path differs.

use rizer_etf::Term;
use rizer_symbols::{Atom, Pid, Ref};

/// The decoded tag from a `'$gen_call'` envelope.
#[derive(Debug, Clone)]
pub enum GenCallTag {
    /// Legacy path: monitor reference.
    Mref(Ref),
    /// OTP 24+ alias path: alias reference.
    Alias(Ref),
}

/// A fully-decoded `'$gen_call'` message.
#[derive(Debug, Clone)]
pub struct GenCallEnvelope {
    /// The calling pid.
    pub from_pid: Pid,
    /// The reply routing tag.
    pub tag: GenCallTag,
    /// The request payload.
    pub request: Term,
}

/// The atom used in the alias path reply: `'alias'`.
pub(crate) fn alias_atom() -> Atom {
    Atom::from_utf8(b"alias").expect("'alias' is valid UTF-8")
}

/// Try to decode a term as a `'$gen_call'` message.
///
/// Returns `None` if the term is not a gen:call envelope.
pub fn decode_gen_call(term: &Term) -> Option<GenCallEnvelope> {
    // Shape: {'$gen_call', {FromPid, Tag}, Request}
    // where Tag is a monitor Ref (legacy) or ['alias'|AliasRef] (OTP 24+).
    let elements = match term {
        Term::Tuple(els) if els.len() == 3 => els,
        _ => return None,
    };
    match &elements[0] {
        Term::Atom(a) if a.as_str() == "$gen_call" => {}
        _ => return None,
    }
    let from_tuple = match &elements[1] {
        Term::Tuple(t) if t.len() == 2 => t,
        _ => return None,
    };
    let from_pid = match &from_tuple[0] {
        Term::Pid(p) => p.clone(),
        _ => return None,
    };
    let tag = match &from_tuple[1] {
        Term::Reference(r) => GenCallTag::Mref(r.clone()),
        Term::List {
            elements: list_elems,
            tail,
        } => {
            // ['alias'|AliasRef]
            if list_elems.len() == 1 {
                if let Term::Atom(a) = &list_elems[0] {
                    if a.as_str() == "alias" {
                        if let Term::Reference(r) = tail.as_ref() {
                            GenCallTag::Alias(r.clone())
                        } else {
                            return None;
                        }
                    } else {
                        return None;
                    }
                } else {
                    return None;
                }
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(GenCallEnvelope {
        from_pid,
        tag,
        request: elements[2].clone(),
    })
}
