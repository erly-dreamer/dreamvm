//! Owned value types the substrate operations take and return that are not
//! already owned by `erly-symbols` / `erly-etf`.
//!
//! These are lifted from `erly-node-blocking` (ADR 0034, Open Question 1) so a
//! single canonical definition serves the trait and every implementor; the
//! Node crates `pub use` them to keep existing consumer import paths working
//! (`erly_node_blocking::SendTarget`, etc.).

use erly_etf::Term;
use erly_symbols::{Atom, MonitorTarget, NodeName, Pid, Ref};

/// The target of a substrate `send` call.
pub enum SendTarget {
    /// A local pid on this node.
    LocalPid(Pid),
    /// A pid on a remote node.
    RemotePid(Pid),
    /// A registered name on this node.
    LocalName(Atom),
    /// A registered name on a remote node.
    RemoteName {
        /// The remote node.
        node: NodeName,
        /// The registered name.
        name: Atom,
    },
    /// A process alias on a peer (OTP 24+).
    ///
    /// The `alias_ref` was produced by the peer's `erlang:alias/0,1` BIF.
    /// The wire envelope uses `DOP_ALIAS_SEND` (op 33) per `dist.h:140-183`.
    AliasRef {
        /// The peer node that owns the alias.
        peer_node: NodeName,
        /// The alias reference.
        alias_ref: Ref,
    },
}

/// The target of a substrate `link` or `unlink` call.
pub enum LinkTarget {
    /// A local pid on this node.
    LocalPid(Pid),
    /// A pid on a remote node.
    RemotePid(Pid),
}

/// A decoded `'$gen_call'` envelope as it arrives in a mailbox for a named
/// process.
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

/// Render a [`MonitorTarget`] as a [`crate::MonitorDownTarget`] for a
/// `'DOWN'` message's `Object` field, parameterized by the node the
/// monitored entity lives on.
///
/// `MonitorTarget` is local-only (its `Name` variant is always a local-node
/// registered name -- see `erly_symbols::MonitorTarget`); a fired monitor's
/// DOWN `Object`, by contrast, can name the monitored entity's node. The
/// `node` argument carries that information: the local node sysname for an
/// inbound or outbound-local-name monitor, the peer's node name for an
/// outbound named-remote monitor.
pub fn monitor_target_to_down_target(
    target: &MonitorTarget,
    node: &NodeName,
) -> crate::event::MonitorDownTarget {
    match target {
        MonitorTarget::Pid(pid) => crate::event::MonitorDownTarget::Pid(pid.clone()),
        MonitorTarget::Name(name) => crate::event::MonitorDownTarget::Name {
            name: name.clone(),
            node: node.clone(),
        },
    }
}

/// Render a [`MonitorTarget`] as the `Object` term carried in a `'DOWN'`
/// message, parameterized by the node the monitored entity lives on.
///
/// A pid-target monitor's object is the bare pid; a name-target monitor's
/// object is the `{Name, Node}` 2-tuple OTP `erl_bif_info.c:1810-1814` (and
/// the `erlang:monitor/2` docs) prescribe. `node` is *which* node the
/// monitored entity lives on: the local node sysname for an inbound or
/// outbound-local-name monitor, the peer's node name for an outbound
/// named-remote monitor.
///
/// Lifted from `erly-node-blocking` and `erly-node-tokio` (byte-identical
/// helpers); single home so the two siblings stay in lockstep when the
/// rendering rule evolves (e.g. if OTP ever adds an alias-target DOWN
/// object).
pub fn monitor_target_to_term(target: &MonitorTarget, node: &NodeName) -> Term {
    match target {
        MonitorTarget::Pid(pid) => Term::Pid(pid.clone()),
        MonitorTarget::Name(name) => Term::Tuple(vec![
            Term::Atom(name.clone()),
            Term::Atom(
                Atom::from_utf8(node.as_str().as_bytes()).expect("node name is always valid UTF-8"),
            ),
        ]),
    }
}

/// Try to decode `message` as a `'$gen_cast'` envelope.
///
/// Returns the inner `Msg` if the term matches `{'$gen_cast', Msg}` per
/// `gen.erl:240-340` and `gen_server.erl:cast/2`. Returns `None` otherwise.
///
/// The companion of [`GenCallEnvelope::try_from_term`]: the substrate's
/// driver-side bridge calls this on plain `Message` events to surface
/// `{'$gen_cast', _}` as the typed [`SubstrateEvent::Cast`](crate::SubstrateEvent::Cast)
/// rather than dumping the raw envelope on hosts that already pre-decode
/// `'$gen_call'`.
pub fn try_strip_gen_cast(message: &Term) -> Option<Term> {
    let elements = match message {
        Term::Tuple(e) if e.len() == 2 => e,
        _ => return None,
    };
    match &elements[0] {
        Term::Atom(a) if a.as_str() == "$gen_cast" => Some(elements[1].clone()),
        _ => None,
    }
}

/// Decode the `Tag` field of a `'$gen_call'` envelope.
///
/// Returns `Some(GenCallTag::Mref(r))` for a bare `Reference`, or
/// `Some(GenCallTag::Alias(r))` for the improper list `[alias | Mref]`.
pub(crate) fn decode_gen_call_tag(tag: &Term) -> Option<GenCallTag> {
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

    #[test]
    fn strip_gen_cast_extracts_inner_message() {
        // `{'$gen_cast', Msg}` -- `gen.erl:240-340`.
        let inner = Term::Atom(Atom::from_utf8(b"hello").unwrap());
        let term = Term::Tuple(vec![
            Term::Atom(Atom::from_utf8(b"$gen_cast").unwrap()),
            inner.clone(),
        ]);
        assert_eq!(try_strip_gen_cast(&term), Some(inner));
    }

    #[test]
    fn strip_gen_cast_rejects_gen_call_envelope() {
        // A `'$gen_call'` envelope must NOT be stripped as a cast: the
        // GenCall arm of the bridge handles it.
        let pid = test_pid();
        let mref = test_ref();
        let term = Term::Tuple(vec![
            Term::Atom(Atom::from_utf8(b"$gen_call").unwrap()),
            Term::Tuple(vec![Term::Pid(pid), Term::Reference(mref)]),
            Term::Atom(Atom::from_utf8(b"ping").unwrap()),
        ]);
        assert!(try_strip_gen_cast(&term).is_none());
    }

    #[test]
    fn strip_gen_cast_rejects_plain_message() {
        // A bare atom is a regular message, not a cast.
        let bare = Term::Atom(Atom::from_utf8(b"hello").unwrap());
        assert!(try_strip_gen_cast(&bare).is_none());
    }

    #[test]
    fn strip_gen_cast_rejects_wrong_arity_tuple() {
        // `{'$gen_cast', a, b}` -- arity 3, not the cast envelope.
        let term = Term::Tuple(vec![
            Term::Atom(Atom::from_utf8(b"$gen_cast").unwrap()),
            Term::Atom(Atom::from_utf8(b"a").unwrap()),
            Term::Atom(Atom::from_utf8(b"b").unwrap()),
        ]);
        assert!(try_strip_gen_cast(&term).is_none());
    }
}
