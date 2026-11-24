//! The driver-fed event a host handles.

use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid, Ref};

use crate::substrate::spawn::SpawnRequest;
use crate::substrate::system::SystemMessage;
use crate::substrate::value_types::{GenCallEnvelope, GenCallTag};

/// The `Object` of a fired `'DOWN'` monitor signal.
///
/// OTP's `'DOWN'` message carries either the monitored pid (for a
/// pid-target monitor) or a `{Name, Node}` 2-tuple (for a
/// registered-name monitor) per `erl_proc_sig_queue.c:4946-4960` and
/// `erlang.erl:4546-4560` (the `monitor/2` docs). Prior to this typing
/// the field was carried as a raw `Term`, leaving every caller to
/// re-decode the same two shapes.
///
/// `erly_symbols::MonitorTarget` cannot be reused here even though the
/// variant names match: it carries a *local* name
/// (`MonitorTarget::Name(Atom)`) because monitor *origination* against
/// a remote registered name is a distribution-layer concern, not on the
/// `NodeSubstrate` seam (see the doc on `MonitorTarget::Name`). A
/// *fired* monitor's `Object`, by contrast, can name the monitored
/// entity's node: it is the OTP-canonical `{Name, Node}` 2-tuple, so
/// this enum carries the node identity that the origination type
/// deliberately omits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorDownTarget {
    /// The monitored entity was a pid; the `Object` is the pid itself.
    Pid(Pid),
    /// The monitored entity was a registered name; the `Object` is the
    /// `{Name, Node}` 2-tuple per `erlang.erl:4546-4560`.
    Name {
        /// The registered name.
        name: Atom,
        /// The node the registered name resolved to (the local node for an
        /// inbound or outbound-local-name monitor, the peer's node for an
        /// outbound named-remote monitor).
        node: NodeName,
    },
}

impl MonitorDownTarget {
    /// Render this `Object` as the wire `Term` OTP's `'DOWN'` message carries.
    ///
    /// The inverse of [`try_from_down_object`]: round-trips `Pid(pid)` to
    /// `Term::Pid(pid)` and `Name { name, node }` to the canonical
    /// `{name, node}` 2-tuple of atoms.
    pub fn to_term(&self) -> Term {
        match self {
            MonitorDownTarget::Pid(pid) => Term::Pid(pid.clone()),
            MonitorDownTarget::Name { name, node } => Term::Tuple(vec![
                Term::Atom(name.clone()),
                Term::Atom(node.as_atom().clone()),
            ]),
        }
    }
}

/// Try to decode the `Object` field of a `'DOWN'` message into a typed
/// [`MonitorDownTarget`].
///
/// Recognised shapes per `erl_proc_sig_queue.c:4946-4960` and
/// `erlang.erl:4546-4560`:
///
/// - `Term::Pid(pid)` - pid-target monitor.
/// - `Term::Tuple([Term::Atom(name), Term::Atom(node_atom)])` -
///   name-target monitor; the node atom must parse as a [`NodeName`].
///
/// Returns `None` for any other shape so callers fail loud rather than
/// coerce a malformed wire object into a typed value.
pub fn try_from_down_object(object: &Term) -> Option<MonitorDownTarget> {
    if let Term::Pid(pid) = object {
        return Some(MonitorDownTarget::Pid(pid.clone()));
    }
    if let Term::Tuple(els) = object
        && els.len() == 2
        && let Term::Atom(name) = &els[0]
        && let Term::Atom(node_atom) = &els[1]
        && let Ok(node) = NodeName::from_atom(node_atom.clone())
    {
        return Some(MonitorDownTarget::Name {
            name: name.clone(),
            node,
        });
    }
    None
}

/// An event the caller's drive loop produces and feeds into a host's
/// event handler.
///
/// This is the inbound side of the [`NodeSubstrate`](crate::substrate::NodeSubstrate)
/// contract: it specifies the *event type* a host handles, not a blocking
/// `recv` that produces them. The caller's loop produces these events
/// by blocking, awaiting, or yielding on its own substrate
/// (driver-supplied waiting) and hands each one to the host. Keeping
/// the wait in the driver is what lets one synchronous trait serve the
/// blocking, tokio, and cooperative runtimes alike.
#[derive(Debug, Clone)]
pub enum SubstrateEvent {
    /// A plain message delivered to the process mailbox.
    Message(Term),
    /// An exit signal delivered as a message (the process traps exits).
    Exit {
        /// The pid the exit signal came from.
        from: Pid,
        /// The exit reason.
        reason: Term,
    },
    /// A monitor fired: the monitored target went down.
    MonitorDown {
        /// The monitor reference returned by `monitor`.
        ref_: Ref,
        /// The monitored target: a pid (pid-target monitor) or a
        /// `{Name, Node}` pair (name-target monitor) per
        /// `erl_proc_sig_queue.c:4946-4960`.
        target: MonitorDownTarget,
        /// The DOWN reason.
        reason: Term,
    },
    /// A decoded `'$gen_call'` arrived for this process.
    GenCall {
        /// The decoded envelope; reply via `reply_gen_call`.
        envelope: GenCallEnvelope,
    },
    /// A decoded `'$gen_cast'` arrived for this process.
    ///
    /// Wire shape `{'$gen_cast', Msg}` per `gen.erl:240-340` and
    /// `gen_server.erl:cast/2`. Symmetric with [`GenCall`](Self::GenCall):
    /// the substrate strips the `'$gen_cast'` wrapper so substrate-generic
    /// hosts do not repeat the same one-tag match in every implementation.
    /// Cast is fire-and-forget with no reply contract.
    Cast {
        /// The inner message (the stripped-`'$gen_cast'` payload).
        msg: Term,
    },
    /// A decoded `sys`-protocol message arrived for this process.
    ///
    /// The sys-protocol inbound, mirroring `erly-node-blocking`'s
    /// `MailboxEvent::SysCall`. Wire shape `{system, {FromPid, Tag}, Request}`
    /// per `sys.erl:748-758`. Reply via
    /// [`reply_gen_call`](crate::substrate::NodeSubstrate::reply_gen_call) with a
    /// [`GenCallEnvelope`] reconstructed from `from_pid` and `tag` (the sys and
    /// gen_call reply tags share the same wire shape).
    SysCall {
        /// The caller's pid.
        from_pid: Pid,
        /// The reply tag (same shape as gen_call tags).
        tag: GenCallTag,
        /// The decoded sys message.
        message: SystemMessage,
    },
    /// An inbound `SPAWN_REQUEST` arrived from a peer (e.g. an `erpc:call`).
    ///
    /// The substrate has stashed a reply slot keyed by `request.ref_`; the
    /// host MUST reply, accept or refuse, via
    /// [`reply_spawn_request`](crate::substrate::NodeSubstrate::reply_spawn_request)
    /// with that ref, or the requesting peer waits (its spawn monitor
    /// times out). Every inbound request surfaces as this event, and the
    /// host decides accept / refuse / dispatch in its own event loop.
    SpawnRequest {
        /// The fully-decoded request; reply by `request.ref_`.
        request: Box<SpawnRequest>,
    },
    /// A peer node came up (the substrate established a connection).
    NodeUp(NodeName),
    /// A peer node went down.
    ///
    /// The reason is a substrate-neutral [`Term`]: the Node driver maps
    /// its typed `NodeDownReason` (connection closed, net-tick timeout,
    /// ...) onto a term so the host stays decoupled from any one
    /// substrate's error model. See [`node_down_reason_term`](crate::substrate::node_down_reason_term)
    /// for the canonical lowering.
    NodeDown {
        /// The peer node that went down.
        node: NodeName,
        /// The down reason as a term.
        reason: Term,
    },
}

#[cfg(test)]
mod monitor_down_target_tests {
    use super::*;
    use erly_symbols::Atom;

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("valid atom")
    }

    fn test_pid() -> Pid {
        Pid::new(atom("node@host"), 7, 0, 1)
    }

    fn test_node() -> NodeName {
        NodeName::parse("node@host").expect("valid node name")
    }

    #[test]
    fn decode_pid_target() {
        let pid = test_pid();
        let term = Term::Pid(pid.clone());
        assert_eq!(
            try_from_down_object(&term),
            Some(MonitorDownTarget::Pid(pid))
        );
    }

    #[test]
    fn decode_name_target() {
        // Use a >22-byte node name so `Atom` is `Shared(Arc<str>)` rather than
        // stack-inlined, letting `.as_ptr()` verify shared storage retention.
        let name = atom("worker");
        let expected_node =
            NodeName::parse("long_substrate_node_name@host.example").expect("valid node name");
        let node_atom = atom("long_substrate_node_name@host.example");
        let node_storage = node_atom.as_str().as_ptr();
        let term = Term::Tuple(vec![Term::Atom(name.clone()), Term::Atom(node_atom)]);
        let target = try_from_down_object(&term).expect("valid name target");
        let MonitorDownTarget::Name {
            name: decoded_name,
            node,
        } = target
        else {
            panic!("expected name target");
        };
        assert_eq!(decoded_name, name);
        assert_eq!(node, expected_node);
        assert_eq!(node.as_atom().as_str().as_ptr(), node_storage);
    }

    #[test]
    fn rejects_malformed_object() {
        // A bare atom is not a valid DOWN Object -- the discipline is
        // fail-loud rather than fabricate a Pid / Name from the wrong shape.
        assert_eq!(try_from_down_object(&Term::Atom(atom("worker"))), None);
        // Wrong arity tuple.
        assert_eq!(
            try_from_down_object(&Term::Tuple(vec![Term::Atom(atom("a"))])),
            None
        );
        // Tuple where node is not a valid NodeName atom.
        assert_eq!(
            try_from_down_object(&Term::Tuple(vec![
                Term::Atom(atom("worker")),
                Term::Atom(atom("not_a_node_atom")),
            ])),
            None
        );
    }

    #[test]
    fn to_term_round_trip_pid() {
        let pid = test_pid();
        let target = MonitorDownTarget::Pid(pid.clone());
        assert_eq!(try_from_down_object(&target.to_term()), Some(target));
    }

    #[test]
    fn to_term_round_trip_name() {
        // Use a >22-byte node name so `Atom` is `Shared(Arc<str>)` rather than
        // stack-inlined, letting `.as_ptr()` verify shared storage retention.
        let _ = test_node();
        let target = MonitorDownTarget::Name {
            name: atom("worker"),
            node: NodeName::parse("long_substrate_node_name@host.example")
                .expect("valid node name"),
        };
        let node_storage = target_node_storage(&target);
        let term = target.to_term();
        let Term::Tuple(elements) = &term else {
            panic!("expected name tuple");
        };
        let Term::Atom(node_atom) = &elements[1] else {
            panic!("expected node atom");
        };
        assert_eq!(node_atom.as_str().as_ptr(), node_storage);
        assert_eq!(try_from_down_object(&term), Some(target));
    }

    fn target_node_storage(target: &MonitorDownTarget) -> *const u8 {
        let MonitorDownTarget::Name { node, .. } = target else {
            panic!("expected name target");
        };
        node.as_atom().as_str().as_ptr()
    }
}
