//! `erly-node-tokio`'s `Node` conforms to the `NodeSubstrate` battery.
//!
//! Runs the shared cross-substrate conformance battery (the executable spec of
//! `NodeSubstrate`, in `erly-node-substrate-conformance`) against a real tokio
//! `Node`, via a `NodeSubstrateGuard` held for the whole battery. The same
//! battery runs against `erly-node-blocking` and the foreign stub; running one
//! spec against every implementor is what guards the independently-hand-rolled
//! OTP process semantics against drift (the rules cannot be shared across the
//! substrates, see `docs/by-design.md`).
//!
//! The signal scenarios are entirely synchronous against the locked core (exit /
//! link / monitor mutate state and enqueue mailbox events in-band, no runtime
//! tick needed), so a single guard acquisition drives the whole battery. The
//! only tokio-specific code is `observe`, normalizing the async mailbox's read
//! API into the battery's identity-free [`Observed`] vocabulary -- here a
//! non-trapping kill is an in-band `Killed` event (vs the blocking node's
//! slot-death error).

use std::time::Duration;

use erly_etf::Term;
use erly_node_substrate_conformance::{ConformanceSubject, DownTarget, Observed, run_all};
use erly_node_tokio::{
    AsyncMailbox, MailboxError, MailboxEvent, MailboxOverflowPolicy, Node, NodeConfig, NodeMode,
    NodeSubstrateGuard,
};
use erly_symbols::NodeName;

/// A local newtype holding the substrate guard, so the orphan rule lets this
/// test crate implement the foreign `ConformanceSubject` for the foreign guard.
/// The guard is held for the battery's duration; every op is synchronous on the
/// locked core, so no other lock acquisition is needed.
struct TokioSubject<'a> {
    guard: NodeSubstrateGuard<'a>,
}

impl<'a> ConformanceSubject for TokioSubject<'a> {
    type Substrate = NodeSubstrateGuard<'a>;

    fn substrate(&mut self) -> &mut NodeSubstrateGuard<'a> {
        &mut self.guard
    }

    fn observe(mailbox: &mut AsyncMailbox) -> Vec<Observed> {
        let mut out = Vec::new();
        loop {
            match mailbox.try_recv() {
                Ok(Some(MailboxEvent::Message(t))) => out.push(Observed::Message(t)),
                Ok(Some(MailboxEvent::Exit { reason, .. })) => out.push(Observed::Exit { reason }),
                // A non-trapping kill is delivered in-band as a `Killed` event
                // (the blocking node surfaces it as a slot-death error instead).
                Ok(Some(MailboxEvent::Killed { reason, .. })) => {
                    out.push(Observed::Killed { reason })
                }
                Ok(Some(MailboxEvent::MonitorDown { reason, target, .. })) => {
                    out.push(Observed::Down {
                        reason,
                        target: classify_down_target(&target),
                    })
                }
                // GenCall / SysCall do not appear in the conformance battery
                // (it tests base mailbox semantics, not the decode hook).
                Ok(Some(MailboxEvent::GenCall { .. } | MailboxEvent::SysCall { .. })) => {}
                Ok(None) => break,
                Err(MailboxError::Closed) => break,
            }
        }
        out
    }
}

/// Classify the `target` term of a `MailboxEvent::MonitorDown` into the
/// identity-free [`DownTarget`] shape: `Term::Pid` -> `DownTarget::Pid`
/// (identity stripped); `Term::Tuple([Atom(Name), Atom(Node)])` ->
/// `DownTarget::Name { name }` (the atom is stable across substrates, so
/// it is preserved); anything else -> `DownTarget::Pid` (best-effort
/// fallback that loses information rather than panicking, since the
/// battery's assertion will then surface the mismatch).
fn classify_down_target(target: &Term) -> DownTarget {
    if let Term::Tuple(elems) = target
        && elems.len() == 2
        && let Term::Atom(name) = &elems[0]
        && matches!(elems[1], Term::Atom(_))
    {
        return DownTarget::Name { name: name.clone() };
    }
    DownTarget::Pid
}

fn config() -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("conformance@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse().expect("valid bind addr"),
        creation: 1,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        ..NodeConfig::default()
    }
}

#[tokio::test]
async fn tokio_node_conforms_to_the_substrate_battery() {
    let node = Node::new(config()).expect("node builds");
    {
        let guard = node.substrate().await;
        let mut subject = TokioSubject { guard };
        run_all(&mut subject);
    }
}
