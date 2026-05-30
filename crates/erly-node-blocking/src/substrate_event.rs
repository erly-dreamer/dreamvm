//! `From<MailboxEvent> for SubstrateEvent` (ADR 0034).
//!
//! The driver-supplied bridge: a consumer's poll loop drains concrete
//! [`MailboxEvent`]s from a [`Mailbox`](crate::Mailbox) and converts each into
//! the substrate-neutral [`SubstrateEvent`] a generic host
//! (`erly-genserver-blocking`, ...) consumes. Every variant maps 1:1 except
//! `NodeDown`, whose typed [`NodeDownReason`] is lowered to an OTP-faithful
//! `nodedown_reason` atom term (see below).

use erly_etf::Term;
use erly_node_substrate::SubstrateEvent;
use erly_symbols::Atom;

use crate::events::NodeDownReason;
use crate::mailbox::MailboxEvent;

impl From<MailboxEvent> for SubstrateEvent {
    fn from(event: MailboxEvent) -> Self {
        match event {
            MailboxEvent::Message(term) => SubstrateEvent::Message(term),
            MailboxEvent::Exit { from, reason } => SubstrateEvent::Exit { from, reason },
            MailboxEvent::MonitorDown {
                ref_,
                target,
                reason,
            } => SubstrateEvent::MonitorDown {
                ref_,
                target,
                reason,
            },
            MailboxEvent::GenCall { envelope } => SubstrateEvent::GenCall { envelope },
            MailboxEvent::SysCall {
                from_pid,
                tag,
                message,
            } => SubstrateEvent::SysCall {
                from_pid,
                tag,
                message,
            },
            MailboxEvent::NodeUp(node) => SubstrateEvent::NodeUp(node),
            MailboxEvent::NodeDown { node, reason } => SubstrateEvent::NodeDown {
                node,
                reason: node_down_reason_term(&reason),
            },
        }
    }
}

/// Lower a typed [`NodeDownReason`] to its OTP `nodedown_reason` atom term.
///
/// This is the one intentionally-lossy conversion in the bridge: the typed
/// reason (which carries, in the `Error` arm, a downcastable source chain)
/// collapses to a bare atom. That is deliberate -- `SubstrateEvent::NodeDown`'s
/// `reason` is a substrate-neutral `Term` so the host stays decoupled from any
/// one substrate's error model, and the gen_server host ignores the reason
/// entirely (it only surfaces `{nodedown, Node}` to `handle_info`, dropping the
/// reason, per `net_kernel`'s `monitor_nodes` default). A substrate that wants
/// the typed reason consumes `MailboxEvent` directly rather than through this
/// bridge.
///
/// The atom names are OTP's `nodedown_reason` values (ADR 0026):
/// `connection_closed`, `net_tick_timeout`, `send_net_tick_failed`.
///
/// - [`NodeDownReason::Closed`] -> `connection_closed` (clean TCP close).
/// - [`NodeDownReason::TickTimeout`] and [`NodeDownReason::PeerNotResponding`]
///   -> `net_tick_timeout` (the peer stopped answering ticks).
/// - [`NodeDownReason::Error`] -> `send_net_tick_failed`: the `Error` arm is
///   produced from the wire-level `SendNetTickFailed` (a transport-write
///   failure), so this is its faithful atom.
fn node_down_reason_term(reason: &NodeDownReason) -> Term {
    let name = match reason {
        NodeDownReason::Closed => "connection_closed",
        NodeDownReason::TickTimeout | NodeDownReason::PeerNotResponding => "net_tick_timeout",
        NodeDownReason::Error(_) => "send_net_tick_failed",
    };
    Term::Atom(Atom::from_utf8(name.as_bytes()).expect("static nodedown_reason atom"))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use erly_symbols::{NodeName, Pid};

    use super::*;

    fn node(s: &str) -> NodeName {
        NodeName::parse(s).expect("valid node name")
    }

    fn atom(s: &str) -> Term {
        Term::Atom(Atom::from_utf8(s.as_bytes()).expect("valid atom"))
    }

    fn pid(id: u32) -> Pid {
        let a = Atom::from_utf8(b"n@h").expect("valid atom");
        Pid::new(a, id, 0, 1)
    }

    #[test]
    fn node_down_maps_reason_to_otp_atom() {
        let peer = node("peer@127.0.0.1");

        let ev = SubstrateEvent::from(MailboxEvent::NodeDown {
            node: peer.clone(),
            reason: NodeDownReason::Closed,
        });
        match ev {
            SubstrateEvent::NodeDown { node, reason } => {
                assert_eq!(node, peer);
                assert_eq!(reason, atom("connection_closed"));
            }
            other => panic!("expected NodeDown, got {other:?}"),
        }

        let ev = SubstrateEvent::from(MailboxEvent::NodeDown {
            node: peer.clone(),
            reason: NodeDownReason::TickTimeout,
        });
        assert!(matches!(
            ev,
            SubstrateEvent::NodeDown { reason, .. } if reason == atom("net_tick_timeout")
        ));

        let ev = SubstrateEvent::from(MailboxEvent::NodeDown {
            node: peer.clone(),
            reason: NodeDownReason::PeerNotResponding,
        });
        assert!(matches!(
            ev,
            SubstrateEvent::NodeDown { reason, .. } if reason == atom("net_tick_timeout")
        ));

        #[derive(Debug)]
        struct Boom;
        impl std::fmt::Display for Boom {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("boom")
            }
        }
        impl std::error::Error for Boom {}
        let ev = SubstrateEvent::from(MailboxEvent::NodeDown {
            node: peer,
            reason: NodeDownReason::Error(Arc::new(Boom)),
        });
        assert!(matches!(
            ev,
            SubstrateEvent::NodeDown { reason, .. } if reason == atom("send_net_tick_failed")
        ));
    }

    #[test]
    fn message_maps_one_to_one() {
        let ev = SubstrateEvent::from(MailboxEvent::Message(atom("hello")));
        assert!(matches!(ev, SubstrateEvent::Message(t) if t == atom("hello")));
    }

    #[test]
    fn exit_maps_one_to_one() {
        let from = pid(7);
        let ev = SubstrateEvent::from(MailboxEvent::Exit {
            from: from.clone(),
            reason: atom("shutdown"),
        });
        match ev {
            SubstrateEvent::Exit { from: f, reason } => {
                assert_eq!(f, from);
                assert_eq!(reason, atom("shutdown"));
            }
            other => panic!("expected Exit, got {other:?}"),
        }
    }
}
