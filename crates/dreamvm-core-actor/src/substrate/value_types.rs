//! Owned value types the substrate operations take and return that are
//! not already owned by `erly-symbols` / `erly-etf`.
//!
//! The Node crates re-export these so callers can keep their existing
//! import paths (`erly_node_blocking::SendTarget`, etc.).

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
/// monitor `Reference` (local path), `[alias | AliasRef]` (remote path, OTP
/// 24+), or the `gen_server:multi_call/4` tag
/// `[[alias | AliasRef] | MonitorRef]`.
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
    /// Alias-routed path (OTP 24+).
    ///
    /// `alias_ref` selects the `DOP_ALIAS_SEND` route. `reply_tag` is the
    /// complete tag received in the call and must be echoed unchanged in
    /// `{Tag, Reply}`. Keeping both matters for `gen_server:multi_call/4`,
    /// whose tag is `[[alias | AliasRef] | MonitorRef]`.
    Alias {
        /// The alias reference used for distribution routing.
        alias_ref: Ref,
        /// The complete original tag term used in the reply tuple.
        reply_tag: Term,
    },
}

impl GenCallEnvelope {
    /// Attempt to decode a term as a `'$gen_call'` envelope. Returns `None`
    /// if the shape does not match.
    ///
    /// Recognised shapes (per `gen.erl:240-282`):
    ///
    /// - `{'$gen_call', {FromPid, Mref}, Request}`: bare monitor ref (local)
    /// - `{'$gen_call', {FromPid, [alias | Mref]}, Request}`: alias cons cell
    ///   (remote, OTP 24+)
    /// - `{'$gen_call', {FromPid, [[alias | Alias] | Mon]}, Request}`:
    ///   `gen_server:multi_call/4`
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

/// Render a [`MonitorTarget`] as a [`crate::substrate::MonitorDownTarget`] for a
/// `'DOWN'` message's `Object` field, parameterized by the node the
/// monitored entity lives on.
///
/// `MonitorTarget` is local-only (its `Name` variant is always a local-node
/// registered name; see `erly_symbols::MonitorTarget`); a fired monitor's
/// DOWN `Object`, by contrast, can name the monitored entity's node. The
/// `node` argument carries that information: the local node sysname for an
/// inbound or outbound-local-name monitor, the peer's node name for an
/// outbound named-remote monitor.
pub fn monitor_target_to_down_target(
    target: &MonitorTarget,
    node: &NodeName,
) -> crate::substrate::event::MonitorDownTarget {
    match target {
        MonitorTarget::Pid(pid) => crate::substrate::event::MonitorDownTarget::Pid(pid.clone()),
        MonitorTarget::Name(name) => crate::substrate::event::MonitorDownTarget::Name {
            name: name.clone(),
            node: node.clone(),
        },
    }
}

/// Render a [`MonitorTarget`] as the `Object` term carried in a `'DOWN'`
/// message, parameterized by the node the monitored entity lives on.
///
/// A pid-target monitor's object is the bare pid; a name-target monitor's
/// object is the `{Name, Node}` 2-tuple that OTP
/// `erl_bif_info.c:1810-1814` (and the `erlang:monitor/2` docs)
/// prescribe. `node` is *which* node the monitored entity lives on: the
/// local node sysname for an inbound or outbound-local-name monitor,
/// the peer's node name for an outbound named-remote monitor.
pub fn monitor_target_to_term(target: &MonitorTarget, node: &NodeName) -> Term {
    match target {
        MonitorTarget::Pid(pid) => Term::Pid(pid.clone()),
        MonitorTarget::Name(name) => Term::Tuple(vec![
            Term::Atom(name.clone()),
            Term::Atom(node.as_atom().clone()),
        ]),
    }
}

/// Try to decode `message` as a `'$gen_cast'` envelope.
///
/// Returns `Ok(Msg)` if the term matches `{'$gen_cast', Msg}` per
/// `gen.erl:240-340` and `gen_server.erl:cast/2`, and `Err(message)` --
/// the term unchanged -- otherwise.
///
/// The companion of [`GenCallEnvelope::try_from_term`]: the substrate's
/// driver-side bridge calls this on plain `Message` events to surface
/// `{'$gen_cast', _}` as the typed [`SubstrateEvent::Cast`](crate::substrate::SubstrateEvent::Cast)
/// rather than dumping the raw envelope on hosts that already pre-decode
/// `'$gen_call'`.
///
/// Consumes the term and hands the payload back by move. Every caller
/// already owns the message and needs it back on the non-cast path, which
/// is why this returns `Result<Term, Term>` rather than `Option<Term>`:
/// the borrowing shape forced a deep copy of the whole cast payload on
/// each message.
pub fn try_strip_gen_cast(mut message: Term) -> Result<Term, Term> {
    let is_cast = matches!(&message, Term::Tuple(elements)
        if elements.len() == 2
            && matches!(&elements[0], Term::Atom(a) if a.as_str() == "$gen_cast"));
    if !is_cast {
        return Err(message);
    }
    // `Term`'s manual `Drop` blocks destructuring an owned term (E0509), so
    // the payload moves out through a field-level pop on `&mut`.
    let Term::Tuple(elements) = &mut message else {
        unreachable!("checked as a tuple above");
    };
    Ok(elements.pop().expect("checked as arity 2"))
}

/// Decode the `Tag` field of a `'$gen_call'` envelope.
///
/// Returns `Some(GenCallTag::Mref(r))` for a bare `Reference`, or an
/// alias-routed tag retaining both its routing reference and complete
/// original term.
pub(crate) fn decode_gen_call_tag(tag: &Term) -> Option<GenCallTag> {
    match tag {
        Term::Reference(r) => Some(GenCallTag::Mref(r.clone())),
        Term::List { elements, tail } if elements.len() == 1 => {
            let alias_ref = decode_alias_cons(tag).or_else(|| {
                // gen_server:multi_call/4:
                // [[alias | AliasRef] | MonitorRef]
                matches!(tail.as_ref(), Term::Reference(_))
                    .then(|| decode_alias_cons(&elements[0]))
                    .flatten()
            })?;
            Some(GenCallTag::Alias {
                alias_ref,
                reply_tag: tag.clone(),
            })
        }
        _ => None,
    }
}

fn decode_alias_cons(tag: &Term) -> Option<Ref> {
    let Term::List { elements, tail } = tag else {
        return None;
    };
    if elements.len() != 1 || !matches!(&elements[0], Term::Atom(atom) if atom.as_str() == "alias")
    {
        return None;
    }
    match tail.as_ref() {
        Term::Reference(alias_ref) => Some(alias_ref.clone()),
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
    fn named_monitor_term_retains_node_atom_storage() {
        // Use a >22-byte node name so `Atom` is `Shared(Arc<str>)` rather than
        // stack-inlined, letting `.as_ptr()` verify shared storage retention.
        let node =
            NodeName::parse("long_substrate_node_name@host.example").expect("valid node name");
        let node_storage = node.as_atom().as_str().as_ptr();

        let term = monitor_target_to_term(&MonitorTarget::Name(Atom::known("worker")), &node);

        let Term::Tuple(elements) = &term else {
            panic!("expected name tuple");
        };
        let Term::Atom(node_atom) = &elements[1] else {
            panic!("expected node atom");
        };
        assert_eq!(node_atom.as_str().as_ptr(), node_storage);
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
            Term::Tuple(vec![Term::Pid(pid.clone()), alias_tag.clone()]),
            Term::SmallInteger(42),
        ]);
        let env = GenCallEnvelope::try_from_term(&term).unwrap();
        assert_eq!(env.from_pid, pid);
        assert!(
            matches!(env.tag, GenCallTag::Alias { alias_ref, reply_tag } if alias_ref == mref && reply_tag == alias_tag)
        );
    }

    #[test]
    fn decode_multi_call_tag_retains_alias_route_and_original_tag() {
        let pid = test_pid();
        let alias_ref = test_ref();
        let monitor_ref =
            Ref::new(Atom::known("test@host"), 1, &[2, 0, 0]).expect("valid monitor ref");
        let alias_tag = Term::List {
            elements: vec![Term::Atom(Atom::known("alias"))],
            tail: Box::new(Term::Reference(alias_ref.clone())),
        };
        let multi_call_tag = Term::List {
            elements: vec![alias_tag],
            tail: Box::new(Term::Reference(monitor_ref)),
        };
        let term = Term::Tuple(vec![
            Term::Atom(Atom::known("$gen_call")),
            Term::Tuple(vec![Term::Pid(pid), multi_call_tag.clone()]),
            Term::Atom(Atom::known("hello")),
        ]);

        let envelope = GenCallEnvelope::try_from_term(&term).expect("multi_call tag decodes");
        match envelope.tag {
            GenCallTag::Alias {
                alias_ref: actual,
                reply_tag,
            } => {
                assert_eq!(actual, alias_ref);
                assert_eq!(reply_tag, multi_call_tag);
            }
            GenCallTag::Mref(_) => panic!("expected alias-routed multi_call tag"),
        }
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
        assert_eq!(try_strip_gen_cast(term), Ok(inner));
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
        // The non-cast path hands the term back untouched.
        assert_eq!(try_strip_gen_cast(term.clone()), Err(term));
    }

    #[test]
    fn strip_gen_cast_rejects_plain_message() {
        // A bare atom is a regular message, not a cast.
        let bare = Term::Atom(Atom::from_utf8(b"hello").unwrap());
        assert_eq!(try_strip_gen_cast(bare.clone()), Err(bare));
    }

    #[test]
    fn strip_gen_cast_rejects_wrong_arity_tuple() {
        // `{'$gen_cast', a, b}` -- arity 3, not the cast envelope.
        let term = Term::Tuple(vec![
            Term::Atom(Atom::from_utf8(b"$gen_cast").unwrap()),
            Term::Atom(Atom::from_utf8(b"a").unwrap()),
            Term::Atom(Atom::from_utf8(b"b").unwrap()),
        ]);
        assert_eq!(try_strip_gen_cast(term.clone()), Err(term));
    }
}
