//! Mode A (initiator-only) unit tests for `rizer-node-tokio`.
//!
//! These tests exercise the core machinery via `MockAsyncAdapter` so they
//! do not require a running OTP node or EPMD daemon. They verify:
//!
//! - Node construction and config validation.
//! - Pid / ref allocation.
//! - Name registration, lookup, and unregistration.
//! - Local mailbox subscribe + deliver.
//! - `spawn_local_named` atomic allocate-subscribe-register.
//! - `send` to a local pid and a local name.
//! - Pending events take (empty and after peer connect/disconnect).

use rizer_node_tokio::{
    MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node, NodeConfig, NodeError, NodeMode,
    SendTarget,
};
use rizer_symbols::{Atom, NodeName};

fn test_config(name: &str) -> NodeConfig {
    NodeConfig {
        name: NodeName::parse(name).expect("valid node name"),
        cookie: "test-cookie".to_owned(),
        mode: NodeMode::Hidden,
        creation: 1,
        ..NodeConfig::default()
    }
}

// ---------------------------------------------------------------------------
// Construction
// ---------------------------------------------------------------------------

#[tokio::test]
async fn node_new_ok() {
    let node = Node::new(test_config("rizer-test@127.0.0.1")).expect("node construction");
    assert_eq!(node.name().as_str(), "rizer-test@127.0.0.1");
    assert_eq!(node.creation(), 1);
}

#[tokio::test]
async fn node_creation_zero_rejected() {
    let mut cfg = test_config("rizer-test@127.0.0.1");
    cfg.creation = 0;
    let result = Node::new(cfg);
    assert!(result.is_err(), "creation=0 must fail");
    assert!(
        matches!(result.unwrap_err(), NodeError::InvalidConfig { .. }),
        "expected InvalidConfig"
    );
}

// ---------------------------------------------------------------------------
// Pid and ref allocation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pid_allocation_monotonic() {
    let node = Node::new(test_config("rizer-alloc@127.0.0.1")).unwrap();
    let p1 = node.local_pid().await;
    let p2 = node.local_pid().await;
    assert_ne!(p1, p2, "consecutive pids must differ");
    // Both pids belong to this node.
    assert_eq!(p1.node().as_str(), "rizer-alloc@127.0.0.1");
}

#[tokio::test]
async fn ref_allocation_monotonic() {
    let node = Node::new(test_config("rizer-refs@127.0.0.1")).unwrap();
    let r1 = node.local_ref().await;
    let r2 = node.local_ref().await;
    assert_ne!(r1, r2, "consecutive refs must differ");
}

// ---------------------------------------------------------------------------
// Name registry
// ---------------------------------------------------------------------------

#[tokio::test]
async fn register_and_whereis() {
    let node = Node::new(test_config("rizer-names@127.0.0.1")).unwrap();
    let pid = node.local_pid().await;
    let name = Atom::from_utf8(b"my_server").unwrap();

    node.register_name(name.clone(), pid.clone()).await.unwrap();
    let found = node.whereis(&name).await;
    assert_eq!(found.as_ref(), Some(&pid));
}

#[tokio::test]
async fn duplicate_registration_fails() {
    let node = Node::new(test_config("rizer-dup@127.0.0.1")).unwrap();
    let pid1 = node.local_pid().await;
    let pid2 = node.local_pid().await;
    let name = Atom::from_utf8(b"singleton").unwrap();

    node.register_name(name.clone(), pid1).await.unwrap();
    let err = node.register_name(name, pid2).await.unwrap_err();
    assert!(
        matches!(err, NodeError::NameAlreadyRegistered { .. }),
        "expected NameAlreadyRegistered"
    );
}

#[tokio::test]
async fn unregister_then_whereis_none() {
    let node = Node::new(test_config("rizer-unreg@127.0.0.1")).unwrap();
    let pid = node.local_pid().await;
    let name = Atom::from_utf8(b"temp").unwrap();

    node.register_name(name.clone(), pid).await.unwrap();
    node.unregister_name(name.clone()).await.unwrap();
    assert!(node.whereis(&name).await.is_none());
}

#[tokio::test]
async fn registered_names_sorted() {
    let node = Node::new(test_config("rizer-sorted@127.0.0.1")).unwrap();
    for n in ["zoo", "alpha", "middle"] {
        let pid = node.local_pid().await;
        node.register_name(Atom::from_utf8(n.as_bytes()).unwrap(), pid)
            .await
            .unwrap();
    }
    let names = node.registered_names().await;
    let strs: Vec<&str> = names.iter().map(|a| a.as_str()).collect();
    assert_eq!(strs, ["alpha", "middle", "zoo"]);
}

// ---------------------------------------------------------------------------
// Mailbox
// ---------------------------------------------------------------------------

#[tokio::test]
async fn subscribe_and_send_local_pid() {
    let node = Node::new(test_config("rizer-mb@127.0.0.1")).unwrap();
    let pid = node.local_pid().await;
    let mut mb = node.subscribe(pid.clone()).await.expect("subscribe");

    node.send(
        SendTarget::LocalPid(pid),
        rizer_etf::Term::Atom(Atom::from_utf8(b"hello").unwrap()),
    )
    .await
    .unwrap();

    let ev = mb.try_recv().unwrap().expect("message should be queued");
    assert!(matches!(ev, MailboxEvent::Message(_)));
}

#[tokio::test]
async fn subscribe_and_send_local_name() {
    let node = Node::new(test_config("rizer-mbname@127.0.0.1")).unwrap();
    let pid = node.local_pid().await;
    let name = Atom::from_utf8(b"echo").unwrap();
    let mut mb = node.subscribe(pid.clone()).await.expect("subscribe");

    node.register_name(name.clone(), pid).await.unwrap();
    node.send(
        SendTarget::LocalName(name),
        rizer_etf::Term::Atom(Atom::from_utf8(b"ping").unwrap()),
    )
    .await
    .unwrap();

    let ev = mb.try_recv().unwrap().expect("message should be queued");
    assert!(matches!(ev, MailboxEvent::Message(_)));
}

#[tokio::test]
async fn send_to_unknown_name_fails() {
    let node = Node::new(test_config("rizer-noname@127.0.0.1")).unwrap();
    let name = Atom::from_utf8(b"ghost").unwrap();
    let err = node
        .send(
            SendTarget::LocalName(name),
            rizer_etf::Term::Atom(Atom::from_utf8(b"msg").unwrap()),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, NodeError::NameNotRegistered { .. }));
}

#[tokio::test]
async fn foreign_pid_subscribe_returns_none() {
    let node = Node::new(test_config("rizer-foreign@127.0.0.1")).unwrap();
    // Build a pid that belongs to a different node.
    let other_node = Atom::from_utf8(b"other@127.0.0.1").unwrap();
    let foreign_pid = rizer_symbols::Pid::new(other_node, 0, 0, 1);
    assert!(node.subscribe(foreign_pid).await.is_none());
}

// ---------------------------------------------------------------------------
// spawn_local_named
// ---------------------------------------------------------------------------

#[tokio::test]
async fn spawn_local_named_atomic() {
    let node = Node::new(test_config("rizer-spawn@127.0.0.1")).unwrap();
    let name = Atom::from_utf8(b"worker").unwrap();
    let opts = MailboxOptions {
        policy: MailboxOverflowPolicy::Unbounded,
        trap_exit: false,
    };
    let (pid, mut mb) = node.spawn_local_named(name.clone(), opts).await.unwrap();

    // Name should be registered.
    assert_eq!(node.whereis(&name).await.as_ref(), Some(&pid));

    // Deliver a message and check it arrives.
    node.send(
        SendTarget::LocalPid(pid.clone()),
        rizer_etf::Term::Atom(Atom::from_utf8(b"test").unwrap()),
    )
    .await
    .unwrap();

    let ev = mb.try_recv().unwrap().expect("message arrived");
    assert!(matches!(ev, MailboxEvent::Message(_)));
}

#[tokio::test]
async fn spawn_local_named_duplicate_fails() {
    let node = Node::new(test_config("rizer-spawn-dup@127.0.0.1")).unwrap();
    let name = Atom::from_utf8(b"unique").unwrap();
    let opts = MailboxOptions {
        policy: MailboxOverflowPolicy::Unbounded,
        trap_exit: false,
    };
    node.spawn_local_named(name.clone(), opts).await.unwrap();

    let opts2 = MailboxOptions {
        policy: MailboxOverflowPolicy::Unbounded,
        trap_exit: false,
    };
    let err = node.spawn_local_named(name, opts2).await.err().unwrap();
    assert!(matches!(err, NodeError::NameAlreadyRegistered { .. }));
}

// ---------------------------------------------------------------------------
// Pending events (empty at startup)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn take_pending_events_empty_initially() {
    let node = Node::new(test_config("rizer-events@127.0.0.1")).unwrap();
    let events = node.take_pending_events().await;
    assert!(events.is_empty());
}

// ---------------------------------------------------------------------------
// Clone shares the same core
// ---------------------------------------------------------------------------

#[tokio::test]
async fn clone_shares_core() {
    let node = Node::new(test_config("rizer-clone@127.0.0.1")).unwrap();
    let node2 = node.clone();

    let pid = node.local_pid().await;
    let name = Atom::from_utf8(b"shared").unwrap();
    node.register_name(name.clone(), pid.clone()).await.unwrap();

    // node2 should see the registration made via node.
    assert_eq!(node2.whereis(&name).await.as_ref(), Some(&pid));
}
