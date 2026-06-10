//! `From<MailboxEvent> for SubstrateEvent` for the tokio node.
//!
//! The driver-supplied bridge: a consumer's async drive loop drains concrete
//! [`MailboxEvent`]s from an [`AsyncMailbox`](crate::AsyncMailbox) and converts
//! each into the substrate-neutral [`SubstrateEvent`] a generic host
//! (`erly-genserver-tokio`, ...) consumes.
//!
//! ## Variant mapping
//!
//! | `MailboxEvent` variant       | `SubstrateEvent` variant          |
//! |------------------------------|-----------------------------------|
//! | `Message({'$gen_cast', M})`  | `Cast { msg: M }`                 |
//! | `Message(term)` (otherwise)  | `Message(term)`                   |
//! | `Exit { from, reason }`      | `Exit { from, reason }`           |
//! | `MonitorDown { .. }`         | `MonitorDown { .. }`              |
//! | `GenCall { envelope }`       | `GenCall { envelope }`            |
//! | `SysCall { .. }`             | `SysCall { .. }`                  |
//! | `Killed { from, reason }`    | `Exit { from, reason }`           |
//!
//! ## Tokio-only: `Killed` maps to `Exit`
//!
//! `MailboxEvent::Killed` is a tokio-side variant with no blocking counterpart.
//! OTP's kill signal always takes the `{'EXIT', From, Reason}` 3-tuple shape
//! (`erl_proc_sig_queue.c` `TUPLE3(.., am_EXIT, xsigd->from, msg)`), identical
//! to a regular exit signal. `SubstrateEvent::Exit` is therefore the faithful
//! mapping; a host that needs to distinguish a killed mailbox from a trapped exit
//! signal consumes `MailboxEvent` directly rather than through this bridge.
//!
//! ## No `NodeUp` / `NodeDown` arms
//!
//! The tokio node delivers peer lifecycle on the **separate** `NodeEvent` stream
//! (not in the mailbox), so `MailboxEvent` carries no `NodeUp` / `NodeDown`
//! variants. The tokio bridge crates that need those events drive both streams
//! (see `erly-pg-host-tokio` for the pattern).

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
            // Tokio-only variant: `Killed` is OTP's `{'EXIT', From, Reason}` shape
            // (erl_proc_sig_queue.c), indistinguishable at the wire from a trapped
            // exit. Map to `Exit` so substrate-generic hosts see the same type they
            // would on a trapping process. A substrate that needs to distinguish the
            // two consumes `MailboxEvent` directly.
            MailboxEvent::Killed { from, reason } => SubstrateEvent::Exit { from, reason },
        }
    }
}

#[cfg(test)]
mod tests {
    use erly_etf::Term;
    use erly_symbols::{Atom, Pid, Ref};

    use super::*;

    fn atom(s: &str) -> Term {
        Term::Atom(Atom::from_utf8(s.as_bytes()).expect("valid atom"))
    }

    fn pid(id: u32) -> Pid {
        let a = Atom::from_utf8(b"n@h").expect("valid atom");
        Pid::new(a, id, 0, 1)
    }

    fn make_ref(id: u32) -> Ref {
        let a = Atom::from_utf8(b"n@h").expect("valid atom");
        Ref::new(a, id, &[id, 0, 0]).expect("valid ref")
    }

    fn make_envelope() -> crate::gen_call::GenCallEnvelope {
        use erly_node_substrate::GenCallEnvelope;
        let from = pid(1);
        let tag = make_ref(42);
        let term = Term::Tuple(vec![
            Term::Atom(Atom::from_utf8(b"$gen_call").expect("valid atom")),
            Term::Tuple(vec![Term::Pid(from), Term::Reference(tag)]),
            atom("ping"),
        ]);
        GenCallEnvelope::try_from_term(&term).expect("valid gen_call term")
    }

    #[test]
    fn message_maps_one_to_one() {
        let ev = SubstrateEvent::from(MailboxEvent::Message(atom("hello")));
        assert!(matches!(ev, SubstrateEvent::Message(t) if t == atom("hello")));
    }

    #[test]
    fn gen_cast_message_maps_to_cast() {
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

    #[test]
    fn killed_maps_to_exit() {
        let from = pid(3);
        let ev = SubstrateEvent::from(MailboxEvent::Killed {
            from: from.clone(),
            reason: atom("kill"),
        });
        match ev {
            SubstrateEvent::Exit { from: f, reason } => {
                assert_eq!(f, from);
                assert_eq!(reason, atom("kill"));
            }
            other => panic!("expected Exit (from Killed), got {other:?}"),
        }
    }

    #[test]
    fn gen_call_maps_one_to_one() {
        let envelope = make_envelope();
        let req = envelope.request.clone();
        let ev = SubstrateEvent::from(MailboxEvent::GenCall { envelope });
        match ev {
            SubstrateEvent::GenCall { envelope: e } => {
                assert_eq!(e.request, req);
            }
            other => panic!("expected GenCall, got {other:?}"),
        }
    }

    #[test]
    fn sys_call_maps_one_to_one() {
        use erly_node_substrate::{GenCallTag, SystemMessage};
        let from = pid(5);
        let tag = GenCallTag::Mref(make_ref(99));
        let ev = SubstrateEvent::from(MailboxEvent::SysCall {
            from_pid: from.clone(),
            tag: tag.clone(),
            message: SystemMessage::GetState,
        });
        match ev {
            SubstrateEvent::SysCall {
                from_pid,
                tag: t,
                message,
            } => {
                assert_eq!(from_pid, from);
                assert!(matches!(t, GenCallTag::Mref(_)));
                assert!(matches!(message, SystemMessage::GetState));
            }
            other => panic!("expected SysCall, got {other:?}"),
        }
    }
}
