//! Unit tests for `rizer-node`.
//!
//! No external EPMD required (except where noted). These run in every
//! `cargo test` invocation.
//!
//! Coverage:
//! - `NodeConfig::validate`: creation=0 rejected; positive creation accepted.
//! - `ProcessRegistry`: monotonic pid allocation; serial wraps on id overflow.
//! - `ProcessRegistry`: ref allocation produces distinct refs with low-word
//!   incrementing first.
//! - `NamedProcessRegistry`: register / whereis / unregister round trip;
//!   duplicate-registration error carries existing pid; unregister-absent errors;
//!   `registered_names` is sorted.
//! - `SpawnResponse::default_refused`: reason atom is `system_limit`.
//! - `NodeError::PidNotLocal`: construction carries the foreign pid.
//! - `Node::start_no_epmd`: binds a real listener; `listen_addr` returns the
//!   bound port (non-zero for port-0 bind).
//! - `Node::start_no_epmd` + real in-process handshake: `poll` returns
//!   `PeerConnected { direction: Inbound }`; `peer_count` goes up.
//! - `Node::connect_at_addr` (outbound, EPMD-free): `poll` returns
//!   `PeerConnected { direction: Outbound }`; peer is in registry.
//! - `Node::disconnect`: removes peer, emits `PeerDisconnected`; subsequent
//!   disconnect errors `PeerNotConnected`.
//! - Failed handshake path: a client with the wrong cookie causes
//!   `InboundHandshakeFailed` in `poll`; peer registry stays empty.

use std::net::SocketAddr;
use std::time::Duration;

use rizer_erldist_blocking::{ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole};
use rizer_erldist_blocking::{DFlag, connect_at};
use rizer_node::identity::ProcessRegistry;
use rizer_node::names::NamedProcessRegistry;
use rizer_node::{
    GlobalStrategy, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig, NodeError,
    NodeEvent, NodeMode, PeerDirection, SpawnResponse,
};
use rizer_symbols::{Atom, NodeName, Pid};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn node_name(s: &str) -> NodeName {
    NodeName::parse(s).expect("valid node name in test")
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom in test")
}

fn bind_addr() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

fn make_config(creation: u32) -> NodeConfig {
    NodeConfig {
        name: node_name("test@127.0.0.1"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: bind_addr(),
        creation,
        spawn_handler: None,
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
    }
}

fn make_config_named(name: &str, creation: u32, cookie: &str) -> NodeConfig {
    NodeConfig {
        name: node_name(name),
        cookie: cookie.to_string(),
        mode: NodeMode::Hidden,
        bind: bind_addr(),
        creation,
        spawn_handler: None,
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
    }
}

fn make_pid(node: &str, id: u32) -> Pid {
    Pid::new(atom(node), id, 0, 1)
}

// ---------------------------------------------------------------------------
// NodeConfig validation
// ---------------------------------------------------------------------------

#[test]
fn config_creation_zero_rejected() {
    let cfg = make_config(0);
    let err = cfg.validate().unwrap_err();
    match err {
        NodeError::InvalidConfig { reason } => {
            assert!(
                reason.contains("creation"),
                "error should mention creation: {reason}"
            );
        }
        other => panic!("expected InvalidConfig, got {other:?}"),
    }
}

#[test]
fn config_positive_creation_accepted() {
    let cfg = make_config(1);
    cfg.validate().expect("creation=1 should be valid");

    let cfg = make_config(42);
    cfg.validate().expect("creation=42 should be valid");
}

#[test]
fn config_missing_cookie_not_rejected() {
    // Cookie validation happens at handshake time, not config time.
    let mut cfg = make_config(1);
    cfg.cookie = String::new();
    cfg.validate()
        .expect("empty cookie should not be rejected at config time");
}

// ---------------------------------------------------------------------------
// ProcessRegistry: pid allocation
// ---------------------------------------------------------------------------

#[test]
fn pid_allocation_monotonic() {
    let node = atom("test@127.0.0.1");
    let mut reg = ProcessRegistry::new(node, 1);

    let p0 = reg.allocate_pid();
    let p1 = reg.allocate_pid();
    let p2 = reg.allocate_pid();

    assert_eq!(p0.id(), 0);
    assert_eq!(p0.serial(), 0);
    assert_eq!(p1.id(), 1);
    assert_eq!(p1.serial(), 0);
    assert_eq!(p2.id(), 2);
    assert_eq!(p2.serial(), 0);
}

#[test]
fn pid_serial_increments_on_id_wrap() {
    let node = atom("test@127.0.0.1");
    let mut reg = ProcessRegistry::new(node, 1);

    // Wind next_id up to u32::MAX - 1.
    reg.set_next_id_for_test(u32::MAX - 1);

    let p_max_minus_1 = reg.allocate_pid();
    assert_eq!(p_max_minus_1.id(), u32::MAX - 1);
    assert_eq!(p_max_minus_1.serial(), 0);

    let p_max = reg.allocate_pid();
    assert_eq!(p_max.id(), u32::MAX);
    assert_eq!(p_max.serial(), 0);

    // id wraps to 0, serial becomes 1.
    let p_wrap = reg.allocate_pid();
    assert_eq!(p_wrap.id(), 0);
    assert_eq!(p_wrap.serial(), 1);

    let p_after = reg.allocate_pid();
    assert_eq!(p_after.id(), 1);
    assert_eq!(p_after.serial(), 1);
}

// ---------------------------------------------------------------------------
// ProcessRegistry: ref allocation
// ---------------------------------------------------------------------------

#[test]
fn ref_allocation_produces_distinct_refs() {
    let node = atom("test@127.0.0.1");
    let mut reg = ProcessRegistry::new(node, 1);

    let r0 = reg.allocate_ref();
    let r1 = reg.allocate_ref();
    let r2 = reg.allocate_ref();

    assert_ne!(r0, r1);
    assert_ne!(r1, r2);
    assert_ne!(r0, r2);
}

#[test]
fn ref_allocation_low_word_increments_first() {
    let node = atom("test@127.0.0.1");
    let mut reg = ProcessRegistry::new(node, 1);

    let r0 = reg.allocate_ref();
    let r1 = reg.allocate_ref();

    // Counter starts at [0,0,0]; first allocation increments to [1,0,0].
    assert_eq!(r0.ids()[0], 1);
    // Second allocation: [2,0,0].
    assert_eq!(r1.ids()[0], 2);
}

// ---------------------------------------------------------------------------
// NamedProcessRegistry
// ---------------------------------------------------------------------------

#[test]
fn named_registry_register_whereis_unregister() {
    let mut reg = NamedProcessRegistry::new();
    let name = atom("foo");
    let pid = make_pid("test@127.0.0.1", 1);

    reg.register_name(name.clone(), pid.clone())
        .expect("first register should succeed");
    let found = reg.whereis(&name);
    assert_eq!(found, Some(pid.clone()));

    reg.unregister_name(name.clone())
        .expect("unregister should succeed");
    assert_eq!(reg.whereis(&name), None);
}

#[test]
fn named_registry_duplicate_registration_errors_with_existing_pid() {
    let mut reg = NamedProcessRegistry::new();
    let name = atom("bar");
    let pid1 = make_pid("test@127.0.0.1", 1);
    let pid2 = make_pid("test@127.0.0.1", 2);

    reg.register_name(name.clone(), pid1.clone()).unwrap();

    let err = reg.register_name(name.clone(), pid2).unwrap_err();
    match err {
        NodeError::NameAlreadyRegistered { name: n, current } => {
            assert_eq!(n, name);
            assert_eq!(current, pid1);
        }
        other => panic!("expected NameAlreadyRegistered, got {other:?}"),
    }
}

#[test]
fn named_registry_unregister_absent_errors() {
    let mut reg = NamedProcessRegistry::new();
    let name = atom("ghost");

    let err = reg.unregister_name(name.clone()).unwrap_err();
    match err {
        NodeError::NameNotRegistered { name: n } => assert_eq!(n, name),
        other => panic!("expected NameNotRegistered, got {other:?}"),
    }
}

#[test]
fn named_registry_registered_names_sorted() {
    let mut reg = NamedProcessRegistry::new();
    reg.register_name(atom("zebra"), make_pid("test@127.0.0.1", 3))
        .unwrap();
    reg.register_name(atom("alpha"), make_pid("test@127.0.0.1", 1))
        .unwrap();
    reg.register_name(atom("mango"), make_pid("test@127.0.0.1", 2))
        .unwrap();

    let names = reg.registered_names();
    let strs: Vec<&str> = names.iter().map(|a| a.as_str()).collect();
    assert_eq!(strs, ["alpha", "mango", "zebra"]);
}

// ---------------------------------------------------------------------------
// SpawnResponse
// ---------------------------------------------------------------------------

#[test]
fn spawn_response_default_refused_is_system_limit() {
    let resp = SpawnResponse::default_refused();
    match resp {
        SpawnResponse::Refused { reason } => {
            assert_eq!(reason.as_str(), "system_limit");
        }
        SpawnResponse::Accepted { .. } => panic!("expected Refused"),
    }
}

// ---------------------------------------------------------------------------
// NodeError construction
// ---------------------------------------------------------------------------

#[test]
fn node_error_pid_not_local_carries_pid() {
    let pid = make_pid("remote@other.host", 99);
    let err = NodeError::PidNotLocal { pid: pid.clone() };
    match err {
        NodeError::PidNotLocal { pid: p } => assert_eq!(p, pid),
        other => panic!("unexpected variant: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Node::start_no_epmd: listener bind
// ---------------------------------------------------------------------------

#[test]
fn start_no_epmd_binds_listener_and_returns_port() {
    let node = Node::start_no_epmd(make_config(7)).expect("start_no_epmd should succeed");
    let addr = node.listen_addr();
    assert_ne!(addr.port(), 0, "OS should assign a non-zero port");
    assert_eq!(node.creation(), 7);
    assert_eq!(node.name().as_str(), "test@127.0.0.1");
    assert_eq!(node.peer_count(), 0);
    node.shutdown().expect("shutdown should succeed");
}

// ---------------------------------------------------------------------------
// Node::start_no_epmd: composes registries (replaces the chunk-1 for_test test)
// ---------------------------------------------------------------------------

#[test]
fn node_start_no_epmd_composes_registries() {
    let mut node = Node::start_no_epmd(make_config(7)).expect("valid config");
    assert_eq!(node.creation(), 7);
    assert_eq!(node.name().as_str(), "test@127.0.0.1");

    let p = node.local_pid();
    assert_eq!(p.id(), 0);
    let r0 = node.local_ref();
    let r1 = node.local_ref();
    assert_ne!(r0, r1);

    let name = atom("svc");
    node.register_name(name.clone(), p.clone()).unwrap();
    assert_eq!(node.whereis(&name), Some(p));
    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Inbound handshake: Node::poll returns PeerConnected
// ---------------------------------------------------------------------------

#[test]
fn poll_returns_peer_connected_on_inbound_handshake() {
    let cookie = "test_cookie_hs";
    let acceptor_name = "acceptor@127.0.0.1";
    let initiator_name = "initiator@127.0.0.1";
    let creation = 3u32;

    let mut node = Node::start_no_epmd(make_config_named(acceptor_name, creation, cookie))
        .expect("start_no_epmd");
    let listen_addr = node.listen_addr();

    // Spawn a thread that performs a real dist initiator handshake.
    let initiator_node = node_name(initiator_name);
    let acceptor_node = node_name(acceptor_name);
    let cookie_str = cookie.to_string();
    let thread = std::thread::spawn(move || {
        let identity = HandshakeIdentity::new(
            initiator_node,
            creation,
            HandshakeRole::Initiator,
            DFlags::default().clear(DFlag::Published),
        );
        connect_at(
            listen_addr,
            &identity,
            &acceptor_node,
            &cookie_str,
            &ConnectOptions::default(),
        )
    });

    // poll until we see the event (up to 5 s).
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut events = Vec::new();
    while events.is_empty() && std::time::Instant::now() < deadline {
        events = node.poll(Duration::from_millis(50));
    }

    let _ = thread.join().expect("client thread panicked");

    let connected: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, NodeEvent::PeerConnected { .. }))
        .collect();
    assert_eq!(connected.len(), 1, "expected one PeerConnected event");
    if let NodeEvent::PeerConnected { node: n, direction } = &connected[0] {
        assert_eq!(n.as_str(), initiator_name);
        assert!(matches!(direction, PeerDirection::Inbound));
    }
    assert_eq!(node.peer_count(), 1);
    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Outbound connect: Node::connect_at_addr + PeerConnected { Outbound }
// ---------------------------------------------------------------------------

#[test]
fn connect_at_addr_registers_peer_and_emits_event() {
    let cookie = "connect_test_cookie";
    let acceptor_name = "acc@127.0.0.1";
    let initiator_name = "init@127.0.0.1";
    let creation = 5u32;

    // Set up a standalone acceptor using bind_without_epmd.
    let acceptor_identity = HandshakeIdentity::new(
        node_name(acceptor_name),
        creation,
        HandshakeRole::Acceptor,
        DFlags::default().clear(DFlag::Published),
    );
    let mut acceptor_listener = rizer_erldist_blocking::bind_without_epmd(
        bind_addr(),
        acceptor_identity,
        cookie.to_string(),
        rizer_erldist_blocking::AcceptOptions::default(),
    )
    .expect("bind_without_epmd for acceptor");
    let acceptor_addr = acceptor_listener.local_addr();

    // Spawn the acceptor thread.
    let acceptor_thread = std::thread::spawn(move || acceptor_listener.accept());

    // Initiator Node connects.
    let mut node = Node::start_no_epmd(make_config_named(initiator_name, creation, cookie))
        .expect("start_no_epmd for initiator");

    let peer = node_name(acceptor_name);
    node.connect_at_addr(&peer, acceptor_addr)
        .expect("connect_at_addr should succeed");

    let _ = acceptor_thread.join().expect("acceptor thread panicked");

    assert_eq!(node.peer_count(), 1);
    assert_eq!(node.peers(), vec![peer.clone()]);

    // Drain the pending PeerConnected event.
    let events = node.poll(Duration::from_millis(1));
    let connected: Vec<_> = events
        .iter()
        .filter(|e| {
            matches!(
                e,
                NodeEvent::PeerConnected {
                    direction: PeerDirection::Outbound,
                    ..
                }
            )
        })
        .collect();
    assert_eq!(
        connected.len(),
        1,
        "expected one Outbound PeerConnected event; got {} total events",
        events.len()
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Disconnect: removes peer, emits PeerDisconnected
// ---------------------------------------------------------------------------

#[test]
fn disconnect_removes_peer_and_emits_event() {
    let cookie = "disc_test_cookie";
    let acceptor_name = "disc_acc@127.0.0.1";
    let initiator_name = "disc_init@127.0.0.1";
    let creation = 2u32;

    // Standalone acceptor.
    let acceptor_identity = HandshakeIdentity::new(
        node_name(acceptor_name),
        creation,
        HandshakeRole::Acceptor,
        DFlags::default().clear(DFlag::Published),
    );
    let mut acceptor_listener = rizer_erldist_blocking::bind_without_epmd(
        bind_addr(),
        acceptor_identity,
        cookie.to_string(),
        rizer_erldist_blocking::AcceptOptions::default(),
    )
    .expect("bind_without_epmd");
    let acceptor_addr = acceptor_listener.local_addr();

    let acceptor_thread = std::thread::spawn(move || acceptor_listener.accept());

    let mut node = Node::start_no_epmd(make_config_named(initiator_name, creation, cookie))
        .expect("start_no_epmd");
    let peer = node_name(acceptor_name);
    node.connect_at_addr(&peer, acceptor_addr)
        .expect("connect_at_addr");
    let _ = acceptor_thread.join().expect("acceptor thread panicked");

    assert_eq!(node.peer_count(), 1);

    node.disconnect(&peer).expect("disconnect should succeed");
    assert_eq!(
        node.peer_count(),
        0,
        "registry should be empty after disconnect"
    );

    // Drain events -- should include PeerDisconnected.
    let events = node.poll(Duration::from_millis(1));
    // poll may also pick up the PeerConnected buffered event, plus PeerDisconnected.
    let disconnected: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, NodeEvent::PeerDisconnected { .. }))
        .collect();
    assert_eq!(disconnected.len(), 1, "expected one PeerDisconnected event");

    // disconnect on absent peer errors.
    let err = node.disconnect(&peer).unwrap_err();
    assert!(
        matches!(err, NodeError::PeerNotConnected { .. }),
        "expected PeerNotConnected, got {err:?}"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Failed inbound handshake: wrong cookie -> InboundHandshakeFailed
// ---------------------------------------------------------------------------

#[test]
fn poll_emits_inbound_handshake_failed_on_bad_cookie() {
    let good_cookie = "good_cookie";
    let bad_cookie = "wrong_cookie";
    let acceptor_name = "auth_acc@127.0.0.1";
    let initiator_name = "auth_init@127.0.0.1";
    let creation = 4u32;

    let mut node = Node::start_no_epmd(make_config_named(acceptor_name, creation, good_cookie))
        .expect("start_no_epmd");
    let listen_addr = node.listen_addr();

    let initiator_node = node_name(initiator_name);
    let acceptor_node = node_name(acceptor_name);
    let thread = std::thread::spawn(move || {
        let identity = HandshakeIdentity::new(
            initiator_node,
            creation,
            HandshakeRole::Initiator,
            DFlags::default().clear(DFlag::Published),
        );
        // This will fail because we use the wrong cookie.
        connect_at(
            listen_addr,
            &identity,
            &acceptor_node,
            bad_cookie,
            &ConnectOptions::default(),
        )
    });

    // poll until we see a failure event (up to 5 s).
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut all_events = Vec::new();
    while std::time::Instant::now() < deadline {
        let mut events = node.poll(Duration::from_millis(50));
        all_events.append(&mut events);
        if all_events
            .iter()
            .any(|e| matches!(e, NodeEvent::InboundHandshakeFailed { .. }))
        {
            break;
        }
    }

    let _ = thread.join(); // ignore the client-side error

    let failed: Vec<_> = all_events
        .iter()
        .filter(|e| matches!(e, NodeEvent::InboundHandshakeFailed { .. }))
        .collect();
    assert!(
        !failed.is_empty(),
        "expected at least one InboundHandshakeFailed"
    );
    assert_eq!(
        node.peer_count(),
        0,
        "peer registry should be empty after failed handshake"
    );

    node.shutdown().unwrap();
}
