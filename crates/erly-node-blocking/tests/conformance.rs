//! `erly-node-blocking`'s `Node` conforms to the `NodeSubstrate` battery.
//!
//! Runs the shared cross-substrate conformance battery (the executable spec of
//! `NodeSubstrate`, in `erly-node-substrate-conformance`) against a real blocking
//! `Node`. The same battery runs against `erly-node-tokio` and the foreign stub;
//! running one spec against every implementor is what guards the
//! independently-hand-rolled OTP process semantics against drift -- the rules
//! cannot be shared across the substrates (see `docs/by-design.md`), so a
//! behavioural differential is the only guard.
//!
//! The only blocking-specific code here is `observe`: it normalizes the
//! blocking mailbox's read API into the battery's identity-free [`Observed`]
//! vocabulary. The starkest normalization is a non-trapping kill, which surfaces
//! here as a slot-death `Err(MailboxError::Killed { reason })` rather than an
//! in-band event.

use std::time::Duration;

use erly_etf::Term;
use erly_node_blocking::{
    GlobalStrategy, Mailbox, MailboxError, MailboxEvent, MailboxOverflowPolicy, NetKernelStrategy,
    Node, NodeConfig, NodeMode,
};
use erly_node_substrate_conformance::{ConformanceSubject, DownTarget, Observed, run_all};
use erly_symbols::NodeName;

/// A local newtype so the orphan rule lets this test crate implement the
/// foreign `ConformanceSubject` trait for the foreign `Node`.
struct BlockingSubject(Node);

impl ConformanceSubject for BlockingSubject {
    type Substrate = Node;

    fn substrate(&mut self) -> &mut Node {
        &mut self.0
    }

    fn observe(mailbox: &mut Mailbox) -> Vec<Observed> {
        let mut out = Vec::new();
        loop {
            match mailbox.try_recv() {
                Ok(Some(MailboxEvent::Message(t))) => out.push(Observed::Message(t)),
                Ok(Some(MailboxEvent::Exit { reason, .. })) => out.push(Observed::Exit { reason }),
                Ok(Some(MailboxEvent::MonitorDown { reason, target, .. })) => {
                    out.push(Observed::Down {
                        reason,
                        target: classify_down_target(&target),
                    })
                }
                // Other variants (GenCall / SysCall) are not exercised by the
                // signal battery; ignore any that slip in.
                Ok(Some(_)) => {}
                Ok(None) => break,
                // A non-trapping kill is a slot-death, not an in-band event.
                Err(MailboxError::Killed { reason }) => {
                    out.push(Observed::Killed { reason });
                    break;
                }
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

fn node() -> Node {
    let config = NodeConfig {
        name: NodeName::parse("conformance@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse().expect("valid bind addr"),
        creation: 1,
        epmd: erly_epmd_blocking::ConnectOptions::default(),
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: None,
        spawn_defer_timeout: None,
    };
    Node::start_no_epmd(config).expect("node starts")
}

#[test]
fn blocking_node_conforms_to_the_substrate_battery() {
    let mut subject = BlockingSubject(node());
    run_all(&mut subject);
    subject.0.shutdown().expect("node shuts down");
}
