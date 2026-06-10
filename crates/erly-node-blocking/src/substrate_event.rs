//! `From<MailboxEvent> for SubstrateEvent` (ADR 0034).
//!
//! The driver-supplied bridge: a consumer's poll loop drains concrete
//! [`MailboxEvent`]s from a [`Mailbox`](crate::Mailbox) and converts each into
//! the substrate-neutral [`SubstrateEvent`] a generic host
//! (`erly-genserver-blocking`, ...) consumes. Every variant maps 1:1.
//!
//! Peer lifecycle (`NodeUp` / `NodeDown`) is delivered on the separate
//! `NodeEvent` stream from `Node::poll`, not in the mailbox. The blocking node
//! never enqueues `NodeUp` or `NodeDown` into a pid's mailbox; those events
//! can be re-added intentionally later if/when `net_kernel:monitor_nodes`
//! delivery is designed for this substrate.

use erly_node_substrate::{SubstrateEvent, try_strip_gen_cast};

use crate::mailbox::MailboxEvent;

impl From<MailboxEvent> for SubstrateEvent {
    fn from(event: MailboxEvent) -> Self {
        match event {
            // `MailboxEvent::Message` is the only path the local mailbox uses
            // for fire-and-forget sends; `'$gen_cast'` is a symmetric pre-decode
            // to `'$gen_call'` so substrate-generic hosts (`erly-genserver-*`)
            // see a typed `Cast` event instead of re-stripping the wrapper.
            MailboxEvent::Message(term) => match try_strip_gen_cast(&term) {
                Some(msg) => SubstrateEvent::Cast { msg },
                None => SubstrateEvent::Message(term),
            },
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
        }
    }
}

#[cfg(test)]
mod tests {
    use erly_etf::Term;
    use erly_symbols::{Atom, Pid};

    use super::*;

    fn atom(s: &str) -> Term {
        Term::Atom(Atom::from_utf8(s.as_bytes()).expect("valid atom"))
    }

    fn pid(id: u32) -> Pid {
        let a = Atom::from_utf8(b"n@h").expect("valid atom");
        Pid::new(a, id, 0, 1)
    }

    #[test]
    fn message_maps_one_to_one() {
        let ev = SubstrateEvent::from(MailboxEvent::Message(atom("hello")));
        assert!(matches!(ev, SubstrateEvent::Message(t) if t == atom("hello")));
    }

    #[test]
    fn gen_cast_message_maps_to_cast() {
        // `Message({'$gen_cast', X})` is pre-decoded into the typed Cast event.
        let inner = atom("hello");
        let envelope = Term::Tuple(vec![atom("$gen_cast"), inner.clone()]);
        let ev = SubstrateEvent::from(MailboxEvent::Message(envelope));
        match ev {
            SubstrateEvent::Cast { msg } => assert_eq!(msg, inner),
            other => panic!("expected Cast, got {other:?}"),
        }
    }

    #[test]
    fn non_cast_message_stays_message() {
        // A regular message is not coerced through the cast strip.
        let raw = Term::Tuple(vec![atom("not_a_cast"), atom("payload")]);
        let ev = SubstrateEvent::from(MailboxEvent::Message(raw.clone()));
        match ev {
            SubstrateEvent::Message(t) => assert_eq!(t, raw),
            other => panic!("expected Message, got {other:?}"),
        }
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
