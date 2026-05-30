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

use erly_node_blocking::{
    GlobalStrategy, Mailbox, MailboxError, MailboxEvent, MailboxOverflowPolicy, NetKernelStrategy,
    Node, NodeConfig, NodeMode,
};
use erly_node_substrate_conformance::{ConformanceSubject, Observed, run_all};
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
                Ok(Some(MailboxEvent::MonitorDown { reason, .. })) => {
                    out.push(Observed::Down { reason })
                }
                // Other variants (NodeUp / NodeDown / GenCall / SysCall) are not
                // exercised by the signal battery; ignore any that slip in.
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
    };
    Node::start_no_epmd(config).expect("node starts")
}

#[test]
fn blocking_node_conforms_to_the_substrate_battery() {
    let mut subject = BlockingSubject(node());
    run_all(&mut subject);
    subject.0.shutdown().expect("node shuts down");
}
