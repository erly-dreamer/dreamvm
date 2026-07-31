//! `impl NodeSubstrate for NodeSubstrateGuard` contract test (ADR 0034).
//!
//! Drives a real tokio `Node` exclusively through the `NodeSubstrate` trait
//! methods, via `let mut sub = node.substrate().await;` then trait calls on
//! `&mut sub`. Proves the seam's unproven half: the sync `NodeSubstrate` trait
//! serves the `Arc<Mutex<NodeCore>>` async node, not only the blocking node and
//! the stub.
//!
//! The cross-substrate proof (the same host code over both `Node` and a foreign
//! stub) lives in `erly-node-substrate-conformance`; this test pins that
//! `NodeSubstrateGuard`'s impl honours the trait contract on its own.

use std::time::Duration;

use erly_etf::Term;
use erly_node_substrate::{GenCallEnvelope, GenCallTag, NodeSubstrate, SpawnOptions};
use erly_node_tokio::{
    MailboxEvent, MailboxOverflowPolicy, Node, NodeConfig, NodeMode, SendTarget,
};
use erly_symbols::{Atom, NodeName, Pid, Ref};

fn make_config(name: &str, creation: u32) -> NodeConfig {
    NodeConfig {
        name: NodeName::parse(name).expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse().expect("valid bind addr"),
        creation,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        ..NodeConfig::default()
    }
}

#[tokio::test]
async fn spawn_local_named_via_trait_registers_and_yields_live_mailbox() {
    let node = Node::new(make_config("substrate-test@127.0.0.1", 1)).unwrap();

    let name = Atom::known("echo_server");
    let (pid, mut mailbox) = {
        let mut sub = node.substrate().await;
        NodeSubstrate::spawn_local_named(&mut sub, name.clone(), SpawnOptions::default())
            .expect("spawn_local_named should succeed for a free name")
    };

    // The name resolves to the spawned pid via the trait `whereis`.
    {
        let sub = node.substrate().await;
        assert_eq!(NodeSubstrate::whereis(&sub, &name), Some(pid.clone()));
    }

    // A send through the trait lands in the spawned mailbox.
    let msg = Term::Atom(Atom::known("ping"));
    {
        let mut sub = node.substrate().await;
        NodeSubstrate::send(&mut sub, SendTarget::LocalName(name.clone()), msg.clone())
            .expect("send to a registered local name should succeed");
    }
    let event = mailbox.recv().await.expect("mailbox recv should not error");
    assert!(matches!(event, MailboxEvent::Message(t) if t == msg));

    // Unregistering through the trait clears the name.
    {
        let mut sub = node.substrate().await;
        NodeSubstrate::unregister(&mut sub, name.clone()).expect("unregister should succeed");
        assert_eq!(NodeSubstrate::whereis(&sub, &name), None);
    }
}

#[tokio::test]
async fn spawn_local_named_via_trait_rejects_duplicate_name() {
    let node = Node::new(make_config("substrate-dup@127.0.0.1", 1)).unwrap();
    let name = Atom::known("only_once");

    let _first = {
        let mut sub = node.substrate().await;
        NodeSubstrate::spawn_local_named(&mut sub, name.clone(), SpawnOptions::default())
            .expect("first registration succeeds")
    };
    let second = {
        let mut sub = node.substrate().await;
        NodeSubstrate::spawn_local_named(&mut sub, name.clone(), SpawnOptions::default())
    };
    assert!(
        second.is_err(),
        "a second spawn under the same name must surface the substrate error"
    );
}

#[tokio::test]
async fn spawn_local_named_rejects_undefined_name_without_leak() {
    use erly_node_tokio::NodeError;
    let node = Node::new(make_config("substrate-undef@127.0.0.1", 1)).unwrap();

    let before = node._test_subscribed_pid_count().await;
    let undefined = Atom::known("undefined");
    let result = {
        let mut sub = node.substrate().await;
        NodeSubstrate::spawn_local_named(&mut sub, undefined.clone(), SpawnOptions::default())
    };
    assert!(
        matches!(result, Err(NodeError::InvalidName)),
        "spawn_local_named(undefined, _) must return InvalidName"
    );
    let after = node._test_subscribed_pid_count().await;
    assert_eq!(
        before, after,
        "rejected spawn_local_named must not allocate or subscribe a pid"
    );
    let sub = node.substrate().await;
    assert!(
        NodeSubstrate::whereis(&sub, &undefined).is_none(),
        "`undefined` is the absence sentinel; whereis must read it as not registered"
    );
}

#[tokio::test]
async fn spawn_local_named_duplicate_rejection_does_not_leak() {
    let node = Node::new(make_config("substrate-dup-leak@127.0.0.1", 1)).unwrap();
    let name = Atom::known("singleton");

    let _first = {
        let mut sub = node.substrate().await;
        NodeSubstrate::spawn_local_named(&mut sub, name.clone(), SpawnOptions::default())
            .expect("first spawn succeeds")
    };
    let after_first = node._test_subscribed_pid_count().await;

    let dup = {
        let mut sub = node.substrate().await;
        NodeSubstrate::spawn_local_named(&mut sub, name.clone(), SpawnOptions::default())
    };
    // Through the substrate guard the error is the concrete `NodeError` (the
    // guard's `Self::Error` is `NodeError`), so we can pin the variant.
    assert!(
        matches!(
            dup,
            Err(erly_node_tokio::NodeError::NameAlreadyRegistered { .. })
        ),
        "duplicate spawn_local_named must return NameAlreadyRegistered"
    );
    assert_eq!(
        node._test_subscribed_pid_count().await,
        after_first,
        "duplicate-name rejection must not allocate or subscribe a second pid"
    );
}

#[tokio::test]
async fn send_to_local_pid_via_trait_reaches_mailbox() {
    let node = Node::new(make_config("substrate-send@127.0.0.1", 2)).unwrap();

    let (pid, mut mailbox) = {
        let mut sub = node.substrate().await;
        NodeSubstrate::spawn_local(&mut sub, SpawnOptions::default())
            .expect("spawn_local cannot fail")
    };

    let msg = Term::Atom(Atom::known("hello"));
    {
        let mut sub = node.substrate().await;
        NodeSubstrate::send(&mut sub, SendTarget::LocalPid(pid), msg.clone())
            .expect("send to a local pid should succeed");
    }
    let event = mailbox.recv().await.expect("mailbox recv should not error");
    assert!(matches!(event, MailboxEvent::Message(t) if t == msg));
}

#[tokio::test]
async fn identity_allocation_via_trait_is_unique() {
    let node = Node::new(make_config("substrate-ids@127.0.0.1", 1)).unwrap();

    let (pid_a, pid_b) = {
        let mut sub = node.substrate().await;
        (
            NodeSubstrate::local_pid(&mut sub),
            NodeSubstrate::local_pid(&mut sub),
        )
    };
    assert_ne!(pid_a, pid_b, "successive local_pid calls must differ");

    let (ref_a, ref_b) = {
        let mut sub = node.substrate().await;
        (
            NodeSubstrate::local_ref(&mut sub),
            NodeSubstrate::local_ref(&mut sub),
        )
    };
    assert_ne!(ref_a, ref_b, "successive local_ref calls must differ");
}

#[tokio::test]
async fn reply_gen_call_via_trait_accepts_envelope() {
    let node = Node::new(make_config("substrate-gencall@127.0.0.1", 1)).unwrap();

    // A reply addressed to a disconnected peer drops silently (Ok) per the
    // Node's fire-and-forget semantics. The point is that the trait method is
    // wired to the guard and surfaces its result, not that a reply is delivered
    // (peer delivery is exercised in realotp / the spike).
    let from_pid = Pid::new(Atom::known("peer@127.0.0.1"), 7, 0, 1);
    let mref = Ref::new(Atom::known("peer@127.0.0.1"), 1, &[1, 0, 0]).unwrap();
    let envelope = GenCallEnvelope {
        from_pid,
        tag: GenCallTag::Mref(mref),
        request: Term::Atom(Atom::known("status")),
    };

    let mut sub = node.substrate().await;
    NodeSubstrate::reply_gen_call(&mut sub, &envelope, Term::Atom(Atom::known("ok")))
        .expect("reply to a disconnected peer drops silently and returns Ok");
}

#[tokio::test]
async fn reply_gen_call_drops_invalid_peer_node_atom_silently() {
    let node = Node::new(make_config("substrate-bad-gencall@127.0.0.1", 1)).unwrap();

    // A `from_pid` whose node atom is not a valid node name is another form
    // of "no reachable peer": no peer entry can exist under it. The
    // conformance battery's `reply_gen_call_returns_ok` pins the
    // unreachable-caller case as a silent drop returning `Ok(())` (OTP
    // `gen:reply/2`, `gen.erl:552-553`), and the blocking sibling reaches the
    // same outcome by looking the peer up by the raw atom.
    let from_pid = Pid::new(Atom::known("nonode"), 7, 0, 1);
    let mref = Ref::new(Atom::known("peer@127.0.0.1"), 1, &[1, 0, 0]).unwrap();
    let envelope = GenCallEnvelope {
        from_pid,
        tag: GenCallTag::Mref(mref),
        request: Term::Atom(Atom::known("status")),
    };

    node.reply_gen_call(&envelope, Term::Atom(Atom::known("ok")))
        .await
        .expect("reply to an unparseable peer node atom drops silently and returns Ok");
}

#[tokio::test]
async fn reply_spawn_request_for_unknown_ref_is_noop_ok() {
    let node = Node::new(make_config("substrate-spawnreply@127.0.0.1", 1)).unwrap();

    // Replying to an unknown ref (never stashed) is a no-op Ok per
    // `NodeCore::reply_spawn_request`.
    let unknown_ref = Ref::new(
        Atom::known("substrate-spawnreply@127.0.0.1"),
        1,
        &[99, 0, 0],
    )
    .unwrap();
    // The requester (OTP `DOP_SPAWN_REPLY` `To`) the host threads through; the
    // ref is unknown to the stash so the call is a no-op regardless.
    let requester = Pid::new(Atom::known("peer@127.0.0.1"), 7, 0, 1);
    let mut sub = node.substrate().await;
    NodeSubstrate::reply_spawn_request(
        &mut sub,
        &unknown_ref,
        &requester,
        erly_node_substrate::SpawnResponse::refused_system_limit(),
    )
    .expect("reply to unknown ref must be a no-op Ok");
}
