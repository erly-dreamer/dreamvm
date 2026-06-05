//! `impl NodeSubstrate for Node` (ADR 0034).
//!
//! Drives a real `Node` exclusively through the `NodeSubstrate` trait methods
//! -- no mocks -- and asserts the operations behave: a named spawn establishes
//! a registered pid + live mailbox, a send to that pid lands in the mailbox,
//! `whereis` resolves the name, `unregister` removes it, and `reply_gen_call`
//! accepts an envelope. The cross-substrate proof (the same host code path on
//! both `Node` and a foreign stub) lives in `erly-node-substrate-conformance`; this
//! test pins that `Node`'s impl honours the trait contract on its own.

use std::time::Duration;

use erly_etf::Term;
use erly_node_blocking::{
    GlobalStrategy, MailboxEvent, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig,
    NodeMode, SendTarget,
};
// Exercise the Node through the trait, not its inherent methods.
use erly_node_substrate::{GenCallEnvelope, GenCallTag, NodeSubstrate, SpawnOptions};
use erly_symbols::{Atom, NodeName, Pid, Ref};

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom in test")
}

fn make_config(creation: u32) -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("substrate-test@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse().expect("valid bind addr"),
        creation,
        epmd: erly_epmd_blocking::ConnectOptions::default(),
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: None,
        spawn_defer_timeout: None,
    }
}

#[test]
fn spawn_local_named_via_trait_registers_and_yields_live_mailbox() {
    let mut node = Node::start_no_epmd(make_config(1)).unwrap();

    let name = atom("echo_server");
    let (pid, mut mailbox) =
        NodeSubstrate::spawn_local_named(&mut node, name.clone(), SpawnOptions::default())
            .expect("spawn_local_named should succeed for a free name");

    // The name resolves to the spawned pid via the trait `whereis`.
    assert_eq!(NodeSubstrate::whereis(&node, &name), Some(pid.clone()));

    // A send through the trait lands in the spawned mailbox.
    let msg = Term::Atom(atom("ping"));
    NodeSubstrate::send(&mut node, SendTarget::LocalName(name.clone()), msg.clone())
        .expect("send to a registered local name should succeed");
    let event = mailbox
        .try_recv()
        .expect("mailbox read should not error")
        .expect("a message should be queued");
    assert!(matches!(event, MailboxEvent::Message(t) if t == msg));

    // Unregistering through the trait clears the name.
    NodeSubstrate::unregister(&mut node, name.clone()).expect("unregister should succeed");
    assert_eq!(NodeSubstrate::whereis(&node, &name), None);

    node.shutdown().unwrap();
}

#[test]
fn spawn_local_named_via_trait_rejects_duplicate_name() {
    let mut node = Node::start_no_epmd(make_config(1)).unwrap();
    let name = atom("only_once");

    let _first = NodeSubstrate::spawn_local_named(&mut node, name.clone(), SpawnOptions::default())
        .expect("first registration succeeds");
    let second = NodeSubstrate::spawn_local_named(&mut node, name.clone(), SpawnOptions::default());
    assert!(
        second.is_err(),
        "a second spawn under the same name must surface the substrate error"
    );

    node.shutdown().unwrap();
}

fn mb_opts() -> erly_node_blocking::MailboxOptions {
    erly_node_blocking::MailboxOptions {
        policy: MailboxOverflowPolicy::Unbounded,
        trap_exit: false,
    }
}

#[test]
fn spawn_local_named_rejects_undefined_name_without_leak() {
    use erly_node_blocking::NodeError;
    let mut node = Node::start_no_epmd(make_config(1)).unwrap();

    let before = node._test_subscribed_pid_count();
    let undefined = atom("undefined");
    let result = node.spawn_local_named(undefined.clone(), mb_opts());
    assert!(
        matches!(result, Err(NodeError::InvalidName)),
        "spawn_local_named(undefined, _) must return InvalidName"
    );
    let after = node._test_subscribed_pid_count();
    assert_eq!(
        before, after,
        "rejected spawn_local_named must not allocate or subscribe a pid"
    );
    assert!(
        node.whereis(&undefined).is_none(),
        "`undefined` is the absence sentinel; whereis must read it as not registered"
    );

    node.shutdown().unwrap();
}

#[test]
fn spawn_local_named_duplicate_rejection_does_not_leak() {
    use erly_node_blocking::NodeError;
    let mut node = Node::start_no_epmd(make_config(1)).unwrap();
    let name = atom("singleton");

    node.spawn_local_named(name.clone(), mb_opts())
        .expect("first spawn succeeds");
    let after_first = node._test_subscribed_pid_count();

    let dup = node.spawn_local_named(name.clone(), mb_opts());
    assert!(
        matches!(dup, Err(NodeError::NameAlreadyRegistered { .. })),
        "duplicate spawn_local_named must return NameAlreadyRegistered"
    );
    assert_eq!(
        node._test_subscribed_pid_count(),
        after_first,
        "duplicate-name rejection must not allocate or subscribe a second pid"
    );

    node.shutdown().unwrap();
}

#[test]
fn spawn_local_via_trait_yields_unnamed_subscribable_pid() {
    let mut node = Node::start_no_epmd(make_config(2)).unwrap();

    let (pid, mut mailbox) = NodeSubstrate::spawn_local(&mut node, SpawnOptions::default())
        .expect("spawn_local cannot fail");

    let msg = Term::Atom(atom("hello"));
    NodeSubstrate::send(&mut node, SendTarget::LocalPid(pid), msg.clone())
        .expect("send to a local pid should succeed");
    let event = mailbox
        .try_recv()
        .expect("mailbox read should not error")
        .expect("a message should be queued");
    assert!(matches!(event, MailboxEvent::Message(t) if t == msg));

    node.shutdown().unwrap();
}

#[test]
fn identity_allocation_via_trait_is_unique() {
    let mut node = Node::start_no_epmd(make_config(1)).unwrap();

    let pid_a = NodeSubstrate::local_pid(&mut node);
    let pid_b = NodeSubstrate::local_pid(&mut node);
    assert_ne!(pid_a, pid_b, "successive local_pid calls must differ");

    let ref_a = NodeSubstrate::local_ref(&mut node);
    let ref_b = NodeSubstrate::local_ref(&mut node);
    assert_ne!(ref_a, ref_b, "successive local_ref calls must differ");

    node.shutdown().unwrap();
}

#[test]
fn reply_gen_call_via_trait_accepts_envelope() {
    let mut node = Node::start_no_epmd(make_config(1)).unwrap();

    // A reply addressed to a peer-less from_pid drops silently (Ok) per the
    // Node's documented fire-and-forget semantics: the routing target is not a
    // connected peer. The point of this assertion is that the trait method is
    // wired to `Node::reply_gen_call` and surfaces its result, not that a reply
    // is delivered (peer delivery is exercised in realotp / the spike).
    let from_pid = Pid::new(atom("peer@127.0.0.1"), 7, 0, 1);
    let mref = Ref::new(atom("peer@127.0.0.1"), 1, &[1, 0, 0]).unwrap();
    let envelope = GenCallEnvelope {
        from_pid,
        tag: GenCallTag::Mref(mref),
        request: Term::Atom(atom("status")),
    };

    NodeSubstrate::reply_gen_call(&mut node, &envelope, Term::Atom(atom("ok")))
        .expect("reply to a disconnected peer drops silently and returns Ok");

    node.shutdown().unwrap();
}
