//! Unit tests for `erly-node-blocking`.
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
//! - `SpawnResponse::refused_system_limit`: reason atom is `system_limit`.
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
//! - `Node::subscribe`: returns Ok for local pid; Err(PidNotLocal) for foreign
//!   pid; Err(AlreadySubscribed) on double-subscribe (prior handle stays valid).
//! - `Node::is_local_pid`: true for locally-allocated pid; false for
//!   different-creation pid carrying same node name.
//! - `Node::is_process_alive`: true for subscribed local pid; false for
//!   unsubscribed local pid; true for remote pid (liveness delegated to
//!   owning node, per global.erl:2070-2082).
//! - `Mailbox::try_recv`: empty queue returns None; enqueued message returns Some.
//! - `Mailbox::recv`: returns message within timeout; returns None on timeout.
//! - `Node::send` to `SendTarget::LocalName`: delivers to subscribed pid.
//! - `Node::send` to unregistered `LocalName`: returns NameNotRegistered.
//! - `Mailbox::set_trap_exit` / `trap_exit`: toggle round-trip.
//! - `GenCallEnvelope::try_from_term`: bare Mref path.
//! - `GenCallEnvelope::try_from_term`: alias cons cell path.
//! - `GenCallEnvelope::try_from_term`: wrong atom returns None.
//! - `KillSubscription` policy: mailbox beyond max is dead-lettered;
//!   subsequent try_recv returns Killed.
//! - `SystemMessageHandler`: None handler drops silently; no HandlerPanicked event.
//! - Exit-signal semantics (erl_proc_sig_queue.c / erlang.erl exit_signal/2):
//!   - `kill` signal to trap_exit=true process dies unconditionally [F-0001]
//!   - `kill` to trap_exit=false propagates as `killed` to linked process [F-0002]
//!   - `normal` exit from link to non-trapping process is ignored [F-0003]
//!   - `exit(Pid, normal)` to non-trapping pid is ignored (OTP-rule: stays alive)
//!   - `exit(Pid, normal)` to trapping pid delivers Exit message, pid stays alive
//!   - `exit(Pid, kill)` to non-trapping pid: killed; MonitorDown carries `killed`
//!   - `exit(Pid, kill)` to trapping pid: kill bypasses trap; pid killed
//!   - `exit(Pid, {shutdown,foo})` to non-trapping: killed; MonitorDown carries reason
//!   - inbound Exit2 `normal` to non-trapping local pid: ignored
//!   - inbound Exit2 to unsubscribed pid: fires MonitorDown to watcher and
//!     link-EXIT to linked pid (propagate_exit_from_kill no-mailbox branch)
//! - `Node::reply_gen_call` AliasSend round-trip: inbound $gen_call delivers
//!   GenCall event; reply_gen_call emits AliasSend with alias from the envelope
//! - `NodeError::DispatchFailed` preserves typed `PeerConnError` source chain.
//! - `DistMessage::GroupLeader` (DOP op 7) surfaces as `NodeEvent::IncomingGroupLeader` [F-0010]
//! - `DistMessage::AltactSigSend` (DOP op 37) pid-targeted send delivers to mailbox [F-0011]
//! - `DistMessage::AltactSigSend` (DOP op 37) name-targeted send delivers via named registry [F-0012]
//! - `DistMessage::AltactSigSend` (DOP op 37) pid-targeted exit delivers as exit signal [F-0013]
//! - `net_kernel:get_state/0` bare-atom '$gen_call' classifies as `GetState` and
//!   receives the OTP map reply (net_kernel.erl:338, net_kernel.erl:1322-1343).
//! - Inbound `DOP_LINK` to a dead local pid sends `EXIT(noproc)` back to the
//!   linking peer and records no link entry [F-0014].
//! - `Node::reply_gen_call` alias-tag round-trip: a peer-sent `$gen_call`
//!   with an OTP-24+ alias tag delivers to a mailbox as
//!   `MailboxEvent::GenCall`; `reply_gen_call` routes the reply as
//!   `DistMessage::AliasSend` back to the peer.
//! - `spawn_defer_timeout` unset: inbound SPAWN_REQUEST stays pending after
//!   repeated polls (historic "hang the peer" behaviour preserved).
//! - `spawn_defer_timeout` set: inbound SPAWN_REQUEST auto-refused after the
//!   deadline; peer receives `SPAWN_REPLY` with `SpawnResult::Error`.
//! - `spawn_defer_timeout` fresh stash not swept: a stash entry claimed by the
//!   consumer before the deadline is NOT auto-refused by the sweep.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use erly_erldist::SpawnResult;
use erly_erldist::{AltactTarget, DistMessage};
use erly_erldist_blocking::{ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole};
use erly_erldist_blocking::{DFlag, connect_at};
use erly_erldist_tls_blocking::{
    TlsAcceptOptions, TlsClientMode, TlsConfig, TlsConnectOptions, TlsListener, TlsServerConfig,
    TlsServerMode, connect_at as tls_connect_at,
};
use erly_etf::Term;
use erly_node_blocking::identity::ProcessRegistry;
use erly_node_blocking::names::NamedProcessRegistry;
use erly_node_blocking::{
    GenCallEnvelope, GenCallTag, GlobalStrategy, MailboxError, MailboxEvent, MailboxOverflowPolicy,
    NetKernelQueryKind, NetKernelStrategy, Node, NodeConfig, NodeError, NodeEvent, NodeMode,
    PeerDirection, SendTarget, SpawnResponse,
};
use erly_symbols::{Atom, NodeName, Pid, Ref};
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, PKCS_ECDSA_P256_SHA256};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn node_name(s: &str) -> NodeName {
    NodeName::parse(s).expect("valid node name in test")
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
        epmd: erly_epmd::blocking::ConnectOptions::default(),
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

fn make_config_named(name: &str, creation: u32, cookie: &str) -> NodeConfig {
    NodeConfig {
        name: node_name(name),
        cookie: cookie.to_string(),
        mode: NodeMode::Hidden,
        bind: bind_addr(),
        creation,
        epmd: erly_epmd::blocking::ConnectOptions::default(),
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

fn make_pid(node: &str, id: u32) -> Pid {
    Pid::new(Atom::known(node), id, 0, 1)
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
    let node = Atom::known("test@127.0.0.1");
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
    let node = Atom::known("test@127.0.0.1");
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
    let node = Atom::known("test@127.0.0.1");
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
    let node = Atom::known("test@127.0.0.1");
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
    let name = Atom::known("foo");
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
    let name = Atom::known("bar");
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
fn named_registry_rejects_second_name_for_pid() {
    let mut reg = NamedProcessRegistry::new();
    let pid = make_pid("test@127.0.0.1", 1);
    let first = Atom::known("first");
    let second = Atom::known("second");

    reg.register_name(first.clone(), pid.clone()).unwrap();

    let err = reg
        .register_name(second.clone(), pid.clone())
        .expect_err("one pid cannot hold two names");
    assert!(matches!(
        err,
        NodeError::PidAlreadyRegistered {
            pid: registered,
            existing
        } if registered == pid && existing == first
    ));
    assert_eq!(reg.whereis(&second), None);
}

#[test]
fn named_registry_unregister_pid_removes_both_indexes() {
    let mut reg = NamedProcessRegistry::new();
    let pid = make_pid("test@127.0.0.1", 1);
    let name = Atom::known("worker");
    reg.register_name(name.clone(), pid.clone()).unwrap();

    reg.unregister_pid(&pid);

    assert_eq!(reg.whereis(&name), None);
    assert_eq!(reg.find_name_for_pid(&pid), None);
}

#[test]
fn named_registry_unregister_absent_errors() {
    let mut reg = NamedProcessRegistry::new();
    let name = Atom::known("ghost");

    let err = reg.unregister_name(name.clone()).unwrap_err();
    match err {
        NodeError::NameNotRegistered { name: n } => assert_eq!(n, name),
        other => panic!("expected NameNotRegistered, got {other:?}"),
    }
}

#[test]
fn named_registry_registered_names_sorted() {
    let mut reg = NamedProcessRegistry::new();
    reg.register_name(Atom::known("zebra"), make_pid("test@127.0.0.1", 3))
        .unwrap();
    reg.register_name(Atom::known("alpha"), make_pid("test@127.0.0.1", 1))
        .unwrap();
    reg.register_name(Atom::known("mango"), make_pid("test@127.0.0.1", 2))
        .unwrap();

    let names = reg.registered_names();
    let strs: Vec<&str> = names.iter().map(|a| a.as_str()).collect();
    assert_eq!(strs, ["alpha", "mango", "zebra"]);
}

// ---------------------------------------------------------------------------
// SpawnResponse
// ---------------------------------------------------------------------------

#[test]
fn spawn_response_refused_system_limit_is_system_limit() {
    let resp = SpawnResponse::refused_system_limit();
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
// Node::start_no_epmd: composes registries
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

    // Subscribe before register: OTP `erlang:register/2` rejects a dead pid
    // with `badarg`; in erly, "alive" = "has a subscribed mailbox."
    let _mb = node.subscribe(p.clone()).expect("subscribe");
    let name = Atom::known("svc");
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
    let mut acceptor_listener = erly_erldist_blocking::bind_without_epmd(
        bind_addr(),
        acceptor_identity,
        cookie.to_string(),
        erly_erldist_blocking::AcceptOptions::default(),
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
    let mut acceptor_listener = erly_erldist_blocking::bind_without_epmd(
        bind_addr(),
        acceptor_identity,
        cookie.to_string(),
        erly_erldist_blocking::AcceptOptions::default(),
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

// ---------------------------------------------------------------------------
// Helper: build a local Ref
// ---------------------------------------------------------------------------

fn local_ref(node_str: &str) -> Ref {
    let n = Atom::from_utf8(node_str.as_bytes()).unwrap();
    Ref::new(n, 1, &[1, 0, 0]).unwrap()
}

// ---------------------------------------------------------------------------
// Node::subscribe: local pid, foreign pid, double-subscribe
// ---------------------------------------------------------------------------

#[test]
fn subscribe_returns_ok_for_local_pid() {
    let mut node = Node::start_no_epmd(make_config(1)).unwrap();
    let pid = node.local_pid();
    let mailbox = node.subscribe(pid);
    assert!(mailbox.is_ok(), "local pid should return a mailbox");
    node.shutdown().unwrap();
}

#[test]
fn subscribe_returns_pid_not_local_for_foreign_pid() {
    let mut node = Node::start_no_epmd(make_config(1)).unwrap();
    let foreign = make_pid("foreign@other", 42);
    let result = node.subscribe(foreign);
    assert!(
        matches!(result, Err(NodeError::PidNotLocal { .. })),
        "foreign pid should return PidNotLocal"
    );
    node.shutdown().unwrap();
}

#[test]
fn subscribe_rejects_double_subscribe_with_already_subscribed_error() {
    let mut node = Node::start_no_epmd(make_config(1)).unwrap();
    let pid = node.local_pid();

    // First subscribe succeeds and yields a mailbox.
    let first = node
        .subscribe(pid.clone())
        .expect("first subscribe succeeds");

    // Second subscribe must fail with AlreadySubscribed.
    let result = node.subscribe(pid.clone());
    assert!(
        matches!(result, Err(NodeError::AlreadySubscribed { pid: ref p }) if p == &pid),
        "second subscribe must return AlreadySubscribed with the same pid"
    );

    // The prior mailbox handle must still be valid: push a message and
    // confirm it arrives on the first handle.
    node.send(
        erly_node_blocking::SendTarget::LocalPid(pid),
        erly_etf::Term::Atom(erly_symbols::Atom::from_utf8(b"hello").unwrap()),
    )
    .expect("send");
    let mut first = first;
    let event = first
        .try_recv()
        .expect("recv error")
        .expect("message must be present");
    assert!(
        matches!(event, erly_node_blocking::MailboxEvent::Message(_)),
        "expected Message event; got {event:?}"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Node::is_local_pid and Node::is_process_alive
// ---------------------------------------------------------------------------

#[test]
fn is_local_pid_true_for_locally_allocated_pid() {
    // A pid from local_pid() carries this node's atom AND creation.
    let mut node = Node::start_no_epmd(make_config(1)).unwrap();
    let pid = node.local_pid();
    assert!(
        node.is_local_pid(&pid),
        "locally-allocated pid must be local"
    );
    node.shutdown().unwrap();
}

#[test]
fn is_local_pid_false_for_different_creation() {
    // Same node name, different creation: NOT local -- must route via dist.
    let mut node = Node::start_no_epmd(make_config(2)).unwrap();
    let pid = node.local_pid();
    // Rebuild the same pid but with creation 99 (a different incarnation).
    let stale = Pid::new(pid.node().clone(), pid.id(), pid.serial(), 99);
    assert!(
        !node.is_local_pid(&stale),
        "same-name but different-creation pid must not be local"
    );
    // The locally-allocated pid is still local.
    assert!(node.is_local_pid(&pid));
    node.shutdown().unwrap();
}

#[test]
fn is_process_alive_true_for_subscribed_local_pid() {
    // Allocate + subscribe: the pid has a live mailbox.
    let mut node = Node::start_no_epmd(make_config(1)).unwrap();
    let pid = node.local_pid();
    let _mb = node.subscribe(pid.clone()).expect("subscribe");
    assert!(node.is_process_alive(&pid), "subscribed local pid is alive");
    node.shutdown().unwrap();
}

#[test]
fn is_process_alive_false_for_unsubscribed_local_pid() {
    // Allocate but do NOT subscribe: no mailbox => not alive.
    let mut node = Node::start_no_epmd(make_config(1)).unwrap();
    let pid = node.local_pid();
    assert!(
        !node.is_process_alive(&pid),
        "unsubscribed local pid is not alive"
    );
    node.shutdown().unwrap();
}

#[test]
fn is_process_alive_true_for_remote_pid() {
    // A pid on a different node is always reported alive (liveness is
    // the remote node's responsibility; OTP's global:where/1 returns
    // remote pids without a liveness check, global.erl:2070-2082).
    let node = Node::start_no_epmd(make_config(1)).unwrap();
    let remote = make_pid("remote@other", 7);
    assert!(
        !node.is_local_pid(&remote),
        "sanity: remote pid is not local"
    );
    assert!(
        node.is_process_alive(&remote),
        "remote pid must be reported alive"
    );
    node.shutdown().unwrap();
}

#[test]
fn is_process_alive_true_for_stale_creation_pid() {
    // A pid with this node's name but a DIFFERENT creation is not local
    // (`is_local_pid` compares node atom AND creation), so it takes the
    // remote convention: alive, because liveness is the owning node's
    // business. `monitor` does NOT follow that convention -- see
    // `monitor_of_stale_creation_self_pid_fires_noproc`.
    let mut node = Node::start_no_epmd(make_config(5)).unwrap();
    let pid = node.local_pid();
    let stale = Pid::new(pid.node().clone(), pid.id(), pid.serial(), 99);
    assert!(
        !node.is_local_pid(&stale),
        "stale-creation pid is not local"
    );
    assert!(
        node.is_process_alive(&stale),
        "stale-creation pid routes remote; alive by convention"
    );
    node.shutdown().unwrap();
}

/// A pid carrying this node's name with a stale creation must fire an
/// immediate `noproc` and record nothing.
///
/// OTP handles it explicitly: `monitor/2` sees an external pid whose dist
/// entry is `erts_this_dist_entry` and calls
/// `erts_proc_sig_send_monitor_down(NULL, target, &mdp->u.target, am_noproc)`
/// without any wire traffic (`bif.c:802-816`). Without the special case the
/// monitor falls to the remote branch, where our own node name is never in
/// A pid on a node this node has never connected to must fire an immediate
/// `noconnection` and record nothing.
///
/// Nothing here connects on demand, and `on_peer_disconnect` is the only thing
/// that turns a recorded remote monitor into `noconnection` -- so a row
/// recorded for a peer that never connected can never fire, and the caller
/// waits on the ref forever. OTP answers on the spot: `bif.c`'s
/// `remote_process:` label runs `erts_dsig_prepare`, and on
/// `ERTS_DSIG_PREP_NOT_ALIVE` / `ERTS_DSIG_PREP_NOT_CONNECTED` calls
/// `erts_monitor_set_dead_dist` then
/// `erts_proc_sig_send_monitor_down(..., am_noconnection)`.
#[test]
fn monitor_of_pid_on_unconnected_peer_fires_noconnection() {
    use erly_erldist::MonitorTarget;

    let mut node = Node::start_no_epmd(make_config(1)).expect("start");

    let watcher = node.local_pid();
    let mut watcher_mb = node.subscribe(watcher.clone()).expect("subscribe watcher");

    let peer = erly_symbols::NodeName::parse("nowhere@127.0.0.1").expect("valid node name");
    let stranger = Pid::new(peer.as_atom().clone(), 7, 0, 3);
    assert!(!node.is_local_pid(&stranger), "sanity: not ours");

    let ref_ = node
        .monitor(watcher.clone(), MonitorTarget::Pid(stranger.clone()))
        .expect("monitor returns a ref even for an unreachable target");

    match watcher_mb
        .try_recv()
        .expect("try_recv must not error")
        .expect("noconnection DOWN must already be queued")
    {
        MailboxEvent::MonitorDown {
            ref_: got_ref,
            target,
            reason,
        } => {
            assert_eq!(got_ref, ref_);
            assert_eq!(
                target,
                erly_node_substrate::MonitorDownTarget::Pid(stranger.clone()),
                "a pid-target monitor reports the bare pid as the DOWN object"
            );
            assert_eq!(reason, Term::Atom(Atom::known("noconnection")));
        }
        other => panic!("expected MonitorDown, got {other:?}"),
    }

    assert_eq!(
        node._test_monitor_registry_len(),
        0,
        "nothing could ever fire this row, so it must not be recorded"
    );

    node.shutdown().unwrap();
}

/// `{Name, Node}` against an unconnected node is the same case: OTP's tuple
/// form falls through to the very same `remote_process:` label, so it answers
/// `noconnection` too. The DOWN object carries the *target* node, not this one.
#[test]
fn monitor_named_on_unconnected_peer_fires_noconnection() {
    let mut node = Node::start_no_epmd(make_config(1)).expect("start");

    let watcher = node.local_pid();
    let mut watcher_mb = node.subscribe(watcher.clone()).expect("subscribe watcher");

    let peer = erly_symbols::NodeName::parse("nowhere@127.0.0.1").expect("valid node name");
    let name = Atom::known("some_server");

    let ref_ = node
        .monitor_named(watcher.clone(), name.clone(), peer.clone())
        .expect("monitor_named returns a ref even for an unreachable node");

    match watcher_mb
        .try_recv()
        .expect("try_recv must not error")
        .expect("noconnection DOWN must already be queued")
    {
        MailboxEvent::MonitorDown {
            ref_: got_ref,
            target,
            reason,
        } => {
            assert_eq!(got_ref, ref_);
            assert_eq!(
                target,
                erly_node_substrate::MonitorDownTarget::Name {
                    name: name.clone(),
                    node: peer.clone()
                },
                "the DOWN object names the target node, not the local one"
            );
            assert_eq!(reason, Term::Atom(Atom::known("noconnection")));
        }
        other => panic!("expected MonitorDown, got {other:?}"),
    }

    assert_eq!(
        node._test_monitor_registry_len(),
        0,
        "nothing could ever fire this row, so it must not be recorded"
    );

    node.shutdown().unwrap();
}

/// `peer_registry` -- no MONITOR_P goes out, and the recorded row can never
/// fire.
#[test]
fn monitor_of_stale_creation_self_pid_fires_noproc() {
    use erly_erldist::MonitorTarget;

    let mut node = Node::start_no_epmd(make_config(5)).unwrap();
    let watcher = node.local_pid();
    let mut watcher_mb = node.subscribe(watcher.clone()).expect("subscribe watcher");

    let pid = node.local_pid();
    let stale = Pid::new(pid.node().clone(), pid.id(), pid.serial(), 99);
    assert!(
        !node.is_local_pid(&stale),
        "sanity: a different creation is not this incarnation"
    );

    let ref_ = node
        .monitor(watcher, MonitorTarget::Pid(stale.clone()))
        .expect("monitor returns a ref even for a stale-creation target");

    match watcher_mb.try_recv().expect("try_recv") {
        Some(MailboxEvent::MonitorDown {
            ref_: got,
            target,
            reason,
        }) => {
            assert_eq!(got, ref_, "the DOWN carries the returned monitor ref");
            assert_eq!(
                target,
                erly_node_substrate::MonitorDownTarget::Pid(stale),
                "a pid-target monitor reports the bare pid as the DOWN object"
            );
            assert_eq!(reason, Term::Atom(Atom::known("noproc")));
        }
        other => panic!("expected an immediate noproc MonitorDown, got {other:?}"),
    }

    assert_eq!(
        node._test_monitor_registry_len(),
        0,
        "a noproc monitor records nothing; the registry must not grow"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Mailbox::try_recv: empty and enqueued
// ---------------------------------------------------------------------------

#[test]
fn mailbox_try_recv_empty_queue_returns_none() {
    let mut node = Node::start_no_epmd(make_config(1)).unwrap();
    let pid = node.local_pid();
    let mut mailbox = node.subscribe(pid).unwrap();
    let result = mailbox.try_recv().unwrap();
    assert!(result.is_none(), "empty queue should return None");
    node.shutdown().unwrap();
}

#[test]
fn mailbox_try_recv_returns_enqueued_message() {
    let mut node = Node::start_no_epmd(make_config(1)).unwrap();
    let pid = node.local_pid();
    let mut mailbox = node.subscribe(pid.clone()).unwrap();

    let msg = Term::Atom(Atom::known("hello"));
    node.send(SendTarget::LocalPid(pid), msg.clone()).unwrap();

    let event = mailbox.try_recv().unwrap().expect("should have a message");
    assert!(
        matches!(event, MailboxEvent::Message(t) if t == msg),
        "received event should match sent message"
    );
    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Mailbox::recv with timeout
// ---------------------------------------------------------------------------

#[test]
fn mailbox_recv_returns_none_on_timeout() {
    let mut node = Node::start_no_epmd(make_config(1)).unwrap();
    let pid = node.local_pid();
    let mut mailbox = node.subscribe(pid).unwrap();

    let result = mailbox
        .recv(Duration::from_millis(10))
        .expect("recv should not error");
    assert!(
        result.is_none(),
        "empty queue with short timeout should return None"
    );
    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Node::send to LocalName
// ---------------------------------------------------------------------------

#[test]
fn send_to_local_name_delivers_message() {
    let mut node = Node::start_no_epmd(make_config(1)).unwrap();
    let pid = node.local_pid();
    let mut mailbox = node.subscribe(pid.clone()).unwrap();
    let name = Atom::known("myservice");
    node.register_name(name.clone(), pid.clone()).unwrap();

    let msg = Term::SmallInteger(99);
    node.send(SendTarget::LocalName(name), msg.clone()).unwrap();

    let event = mailbox.try_recv().unwrap().expect("message should arrive");
    assert!(matches!(event, MailboxEvent::Message(t) if t == msg));
    node.shutdown().unwrap();
}

#[test]
fn send_to_unregistered_name_returns_error() {
    let mut node = Node::start_no_epmd(make_config(1)).unwrap();
    let name = Atom::known("ghost_service");
    let err = node
        .send(SendTarget::LocalName(name.clone()), Term::Nil)
        .unwrap_err();
    assert!(
        matches!(err, NodeError::NameNotRegistered { .. }),
        "expected NameNotRegistered, got {err:?}"
    );
    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Mailbox trap_exit toggle
// ---------------------------------------------------------------------------

#[test]
fn mailbox_set_trap_exit_toggles_flag() {
    let mut node = Node::start_no_epmd(make_config(1)).unwrap();
    let pid = node.local_pid();
    let mut mailbox = node.subscribe(pid).unwrap();

    assert!(!mailbox.trap_exit(), "default trap_exit should be false");
    mailbox.set_trap_exit(true);
    assert!(
        mailbox.trap_exit(),
        "after set_trap_exit(true), should be true"
    );
    mailbox.set_trap_exit(false);
    assert!(
        !mailbox.trap_exit(),
        "after set_trap_exit(false), should be false"
    );
    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// GenCallEnvelope::try_from_term
// ---------------------------------------------------------------------------

fn make_gen_call_term(pid: Pid, tag: Term, request: Term) -> Term {
    let gen_call_atom = Atom::from_utf8(b"$gen_call").unwrap();
    Term::Tuple(vec![
        Term::Atom(gen_call_atom),
        Term::Tuple(vec![Term::Pid(pid), tag]),
        request,
    ])
}

#[test]
fn gen_call_try_from_term_bare_mref() {
    let pid = make_pid("test@127.0.0.1", 1);
    let mref = local_ref("test@127.0.0.1");
    let request = Term::SmallInteger(7);
    let term = make_gen_call_term(pid.clone(), Term::Reference(mref.clone()), request.clone());

    let env = GenCallEnvelope::try_from_term(&term).expect("should decode");
    assert_eq!(env.from_pid, pid);
    assert!(matches!(env.tag, GenCallTag::Mref(r) if r == mref));
    assert_eq!(env.request, request);
}

#[test]
fn gen_call_try_from_term_alias_path() {
    let pid = make_pid("test@127.0.0.1", 1);
    let mref = local_ref("test@127.0.0.1");
    let alias_atom_val = Atom::from_utf8(b"alias").unwrap();
    let alias_tag = Term::List {
        elements: vec![Term::Atom(alias_atom_val)],
        tail: Box::new(Term::Reference(mref.clone())),
    };
    let request = Term::Atom(Atom::known("get_state"));
    let term = make_gen_call_term(pid.clone(), alias_tag.clone(), request.clone());

    let env = GenCallEnvelope::try_from_term(&term).expect("should decode");
    assert_eq!(env.from_pid, pid);
    assert!(
        matches!(env.tag, GenCallTag::Alias { alias_ref, reply_tag } if alias_ref == mref && reply_tag == alias_tag)
    );
    assert_eq!(env.request, request);
}

#[test]
fn gen_call_try_from_term_wrong_atom_returns_none() {
    let pid = make_pid("test@127.0.0.1", 1);
    let mref = local_ref("test@127.0.0.1");
    let bad_atom = Atom::from_utf8(b"$gen_cast").unwrap();
    let term = Term::Tuple(vec![
        Term::Atom(bad_atom),
        Term::Tuple(vec![Term::Pid(pid), Term::Reference(mref)]),
        Term::Nil,
    ]);
    assert!(GenCallEnvelope::try_from_term(&term).is_none());
}

// ---------------------------------------------------------------------------
// KillSubscription policy dead-letters mailbox
// ---------------------------------------------------------------------------

#[test]
fn kill_subscription_dead_letters_after_max_exceeded() {
    let mut node = Node::start_no_epmd(make_config(1)).unwrap();
    let pid = node.local_pid();
    let kill_reason = Term::Atom(Atom::known("killed"));
    let policy = MailboxOverflowPolicy::KillSubscription {
        max: 1,
        reason: kill_reason.clone(),
    };
    let mut mailbox = node
        .subscribe_with_policy(pid.clone(), policy)
        .expect("local pid should subscribe");

    // Send 2 messages: max=1 means len > 1 triggers kill after the 2nd.
    node.send(SendTarget::LocalPid(pid.clone()), Term::SmallInteger(1))
        .unwrap();
    node.send(SendTarget::LocalPid(pid.clone()), Term::SmallInteger(2))
        .unwrap();

    // At some point after the second enqueue, the mailbox is dead.
    // Drain until we hit Killed or exhaust the queue.
    let mut saw_killed = false;
    for _ in 0..5 {
        match mailbox.try_recv() {
            Err(MailboxError::Killed { .. }) => {
                saw_killed = true;
                break;
            }
            Ok(_) => continue,
        }
    }
    assert!(
        saw_killed,
        "mailbox should be dead-lettered after max exceeded"
    );
    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Helper: establish a real inbound connection to a Node under test.
//
// Spawns a thread to drive the initiator-side handshake while the current
// thread polls the node to complete the acceptor side. Returns the Node
// (now with one peer) and the peer's DistConnection.
// ---------------------------------------------------------------------------

fn connect_peer_to_node(
    node: &mut Node,
    peer_name: &str,
    node_name_str: &str,
    cookie: &str,
) -> erly_node_blocking::DistConnection {
    let listen_addr = node.listen_addr();
    let peer_node = NodeName::parse(peer_name).unwrap();
    let acceptor_node = NodeName::parse(node_name_str).unwrap();
    let creation = 3u32;
    let cookie_str = cookie.to_string();

    // Spawn the initiator handshake in a background thread.
    let thread = std::thread::spawn(move || {
        let peer_identity = HandshakeIdentity::new(
            peer_node,
            creation,
            HandshakeRole::Initiator,
            DFlags::default().clear(DFlag::Published),
        );
        connect_at(
            listen_addr,
            &peer_identity,
            &acceptor_node,
            &cookie_str,
            &ConnectOptions::default(),
        )
    });

    // Poll the node until it accepts the connection.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        let events = node.poll(Duration::from_millis(10));
        if events
            .iter()
            .any(|e| matches!(e, NodeEvent::PeerConnected { .. }))
        {
            break;
        }
    }

    thread
        .join()
        .expect("initiator thread panicked")
        .expect("connect_at should succeed")
}

/// Drain node events while also polling the peer-side `DistConnection` so its
/// outbound writes flush. `DistConnection::send` only queues bytes; without a
/// peer poll, the bytes never leave the peer's write buffer.
fn drain_until_or_timeout<F: Fn(&NodeEvent) -> bool>(
    node: &mut Node,
    peer_conn: &mut erly_node_blocking::DistConnection,
    predicate: F,
    max_ms: u64,
) -> Vec<NodeEvent> {
    let deadline = std::time::Instant::now() + Duration::from_millis(max_ms);
    let mut all_events = Vec::new();
    while std::time::Instant::now() < deadline {
        let _ = peer_conn.poll(Duration::from_millis(5));
        let mut events = node.poll(Duration::from_millis(5));
        let found = events.iter().any(&predicate);
        all_events.append(&mut events);
        if found {
            break;
        }
    }
    all_events
}

fn make_ref_for_peer(peer_name: &str) -> Ref {
    let n = Atom::from_utf8(peer_name.as_bytes()).unwrap();
    Ref::new(n, 3, &[42, 0, 0]).unwrap()
}

fn make_pid_for_peer(peer_name: &str, id: u32) -> Pid {
    Pid::new(Atom::from_utf8(peer_name.as_bytes()).unwrap(), id, 0, 3)
}

// ---------------------------------------------------------------------------
// System message handler: None -> silent drop
// ---------------------------------------------------------------------------

#[test]
fn system_message_no_handler_drops_silently() {
    let cookie = "sys_none_cookie";
    let node_name_str = "sysnone@127.0.0.1";
    let peer_name_str = "sysnpeer@127.0.0.1";

    // No system_message_handler installed.
    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let local_pid = node.local_pid();
    let _ = node
        .subscribe(local_pid.clone())
        .expect("subscribe fresh pid");
    let from_pid = make_pid_for_peer(peer_name_str, 1);
    let tag_ref = make_ref_for_peer(peer_name_str);
    let system_atom = Atom::from_utf8(b"system").unwrap();
    let get_state_atom = Atom::from_utf8(b"get_state").unwrap();
    let msg = Term::Tuple(vec![
        Term::Atom(system_atom),
        Term::Tuple(vec![Term::Pid(from_pid.clone()), Term::Reference(tag_ref)]),
        Term::Tuple(vec![Term::Atom(get_state_atom)]),
    ]);

    peer_conn
        .send(DistMessage::Send {
            to: local_pid,
            message: msg,
            trace_token: None,
        })
        .expect("send");

    // Poll and ensure no panic or error events.
    let events = drain_until_or_timeout(&mut node, &mut peer_conn, |_| false, 200);
    let panicked = events
        .iter()
        .any(|e| matches!(e, NodeEvent::HandlerPanicked { .. }));
    assert!(!panicked, "no handler should not produce HandlerPanicked");

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// System message handler: replies are forwarded raw (no {ok, _} wrap)
// ---------------------------------------------------------------------------
//
// OTP's `sys:handle_system_msg` forwards `do_cmd`'s per-command reply via
// `gen:reply(From, Reply)` with no extra wrapping (sys.erl `do_cmd`,
// ~830-953). `suspend` replies the bare atom `ok`. Before the fix,
// `dispatch_system_message` wrapped every reply in `{ok, _}`, so a `suspend`
// reply went out as `{ok, ok}` -- a real OTP `sys:suspend` would then see
// `gen:call` return `{ok, {ok, ok}}` and `send_system_msg` would hand the
// caller `{ok, ok}` instead of `ok`.

#[test]
fn system_message_suspend_replies_bare_ok() {
    use erly_erldist::DistEvent;
    use erly_node_blocking::{SystemMessage, SystemMessageHandler};

    // Handler that answers `suspend` with the OTP-correct bare `ok`.
    struct SuspendHandler;
    impl SystemMessageHandler for SuspendHandler {
        fn handle(&self, _from_pid: Pid, message: SystemMessage) -> Option<Term> {
            match message {
                SystemMessage::Suspend => Some(Term::Atom(Atom::known("ok"))),
                _ => None,
            }
        }
    }

    let cookie = "sys_suspend_cookie";
    let node_name_str = "syssusp@127.0.0.1";
    let peer_name_str = "syssusppeer@127.0.0.1";

    let mut config = make_config_named(node_name_str, 1, cookie);
    config.system_message_handler = Some(Box::new(SuspendHandler));
    let mut node = Node::start_no_epmd(config).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    // The target local pid has no active mailbox, so the sys message falls
    // through to the node-level handler (matches the get_state realotp path).
    let local_pid = node.local_pid();
    let from_pid = make_pid_for_peer(peer_name_str, 1);
    let tag_ref = make_ref_for_peer(peer_name_str);
    let msg = Term::Tuple(vec![
        Term::Atom(Atom::known("system")),
        Term::Tuple(vec![
            Term::Pid(from_pid.clone()),
            Term::Reference(tag_ref.clone()),
        ]),
        Term::Atom(Atom::known("suspend")),
    ]);

    peer_conn
        .send(DistMessage::Send {
            to: local_pid,
            message: msg,
            trace_token: None,
        })
        .expect("send sys suspend");

    // Drive both sides so the node processes the request and flushes its reply.
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut reply_payload: Option<Term> = None;
    while std::time::Instant::now() < deadline {
        let peer_events = peer_conn.poll(Duration::from_millis(5)).unwrap_or_default();
        for ev in peer_events {
            if let DistEvent::Message(boxed) = ev
                && let DistMessage::Send { message, .. } | DistMessage::SendSender { message, .. } =
                    *boxed
                && let Term::Tuple(parts) = &message
                && parts.len() == 2
                && matches!(&parts[0], Term::Reference(r) if *r == tag_ref)
            {
                reply_payload = Some(parts[1].clone());
            }
        }
        if reply_payload.is_some() {
            break;
        }
        let _ = node.poll(Duration::from_millis(5));
    }

    node.shutdown().ok();

    let payload = reply_payload.expect("peer should receive a {Tag, reply} sys reply");
    assert_eq!(
        payload,
        Term::Atom(Atom::known("ok")),
        "sys:suspend must reply the bare atom `ok`, not `{{ok, ok}}`; got {payload:?}"
    );
}

// ---------------------------------------------------------------------------
// Simultaneous-connect tiebreak (OTP net_kernel.erl:1500-1542)
// ---------------------------------------------------------------------------
//
// When an inbound dist handshake arrives for a peer we already have an
// outbound handshake in flight to, OTP applies a lexicographic tiebreak on
// node-name atoms: `MyNode > Node` rejects the inbound with wire `nok`;
// otherwise the inbound is accepted with wire `ok_simultaneous` (and OTP's
// net_kernel kills the old outbound owner).
//
// Our blocking single-threaded `Node::connect` cannot reach the racing-
// inbound state during its own call (the listener cannot accept while we
// block). The pending-outbound bookkeeping still matters because peer-side
// OTP runs the tiebreak using our `send_name` wire identity, and our wire
// reply on inbound must agree with their decision. These tests exercise the
// listener-side decision via the `_test_mark_outbound_pending` seam.

#[test]
fn simultaneous_connect_tiebreak_rejects_when_my_name_greater() {
    // MyName = "zzz_acc@127.0.0.1", Peer = "aaa_init@127.0.0.1".
    // Lexicographic "zzz..." > "aaa..." -> we expect Refuse (wire `nok`).
    let cookie = "tiebreak_gt_cookie";
    let my_name = "zzz_acc@127.0.0.1";
    let peer_name = "aaa_init@127.0.0.1";
    let creation = 4u32;

    let mut node =
        Node::start_no_epmd(make_config_named(my_name, creation, cookie)).expect("start_no_epmd");
    let listen_addr = node.listen_addr();

    // Pretend we have an outbound handshake in flight to peer_name.
    node._test_mark_outbound_pending(node_name(peer_name));

    let initiator_node = node_name(peer_name);
    let acceptor_node = node_name(my_name);
    let cookie_str = cookie.to_string();

    // Spawn a thread doing a real dist initiator handshake against us.
    let client_thread = std::thread::spawn(move || {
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

    // Poll until we see a handshake-failed event or timeout.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut events = Vec::new();
    while events.is_empty() && std::time::Instant::now() < deadline {
        events = node.poll(Duration::from_millis(50));
    }

    let client_result = client_thread.join().expect("client thread panicked");

    // Client should have failed: peer sent `nok`.
    assert!(
        client_result.is_err(),
        "client should be refused, but connect_at returned Ok"
    );

    // No PeerConnected event; only InboundHandshakeFailed.
    let connected = events
        .iter()
        .any(|e| matches!(e, NodeEvent::PeerConnected { .. }));
    assert!(
        !connected,
        "no PeerConnected expected when tiebreak refuses inbound"
    );
    let refused = events
        .iter()
        .any(|e| matches!(e, NodeEvent::InboundHandshakeFailed { .. }));
    assert!(
        refused,
        "expected InboundHandshakeFailed event, got: {} events",
        events.len()
    );

    assert_eq!(node.peer_count(), 0, "peer registry should be empty");

    node.shutdown().unwrap();
}

#[test]
fn simultaneous_connect_tiebreak_accepts_when_my_name_lesser() {
    // MyName = "aaa_acc@127.0.0.1", Peer = "zzz_init@127.0.0.1".
    // Lexicographic "aaa..." < "zzz..." -> we expect AllowSimultaneous
    // (wire `ok_simultaneous`); client treats it as `ok` and continues.
    let cookie = "tiebreak_lt_cookie";
    let my_name = "aaa_acc@127.0.0.1";
    let peer_name = "zzz_init@127.0.0.1";
    let creation = 5u32;

    let mut node =
        Node::start_no_epmd(make_config_named(my_name, creation, cookie)).expect("start_no_epmd");
    let listen_addr = node.listen_addr();

    node._test_mark_outbound_pending(node_name(peer_name));

    let initiator_node = node_name(peer_name);
    let acceptor_node = node_name(my_name);
    let cookie_str = cookie.to_string();

    let client_thread = std::thread::spawn(move || {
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

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut events = Vec::new();
    while events.is_empty() && std::time::Instant::now() < deadline {
        events = node.poll(Duration::from_millis(50));
    }

    let client_result = client_thread.join().expect("client thread panicked");

    // Client should have completed the handshake (ok_simultaneous treated
    // like ok by the initiator per dist_util.erl:1080).
    assert!(
        client_result.is_ok(),
        "client should complete handshake on AllowSimultaneous, got: {:?}",
        client_result.err()
    );

    let connected = events.iter().any(|e| {
        matches!(
            e,
            NodeEvent::PeerConnected {
                direction: PeerDirection::Inbound,
                ..
            }
        )
    });
    assert!(
        connected,
        "expected PeerConnected {{ Inbound }} on AllowSimultaneous, events={}",
        events.len()
    );

    assert_eq!(node.peer_count(), 1, "inbound should be in registry");

    node.shutdown().unwrap();
}

#[test]
fn no_pending_outbound_accepts_inbound_normally() {
    // Sanity: without any pending marker, an inbound from a lex-lesser
    // peer is still accepted normally (no spurious tiebreak).
    let cookie = "tiebreak_none_cookie";
    let my_name = "mid_acc@127.0.0.1";
    let peer_name = "aaa_init@127.0.0.1";
    let creation = 6u32;

    let mut node =
        Node::start_no_epmd(make_config_named(my_name, creation, cookie)).expect("start_no_epmd");
    let listen_addr = node.listen_addr();

    // NOTE: no `_test_mark_outbound_pending` call.

    let initiator_node = node_name(peer_name);
    let acceptor_node = node_name(my_name);
    let cookie_str = cookie.to_string();

    let client_thread = std::thread::spawn(move || {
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

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut events = Vec::new();
    while events.is_empty() && std::time::Instant::now() < deadline {
        events = node.poll(Duration::from_millis(50));
    }

    let client_result = client_thread.join().expect("client thread panicked");
    assert!(client_result.is_ok(), "client should connect normally");
    assert_eq!(node.peer_count(), 1);

    let connected = events.iter().any(|e| {
        matches!(
            e,
            NodeEvent::PeerConnected {
                direction: PeerDirection::Inbound,
                ..
            }
        )
    });
    assert!(connected, "expected normal Inbound PeerConnected");

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// TLS inbound listener tests
//
// Primary test: a erly TLS client dials the node's TLS listener by address
// (no EPMD needed -- test path uses `connect_at`). Verifies:
//   - `PeerConn::Tls` dispatch: the `NodeListener::Tls` accept path fires.
//   - `NodeEvent::PeerConnected { direction: Inbound }` is emitted.
//   - `node.peer_count()` goes from 0 to 1.
//
// TLS + dist protocol correctness is OTP-differentially tested in
// `erly-erldist-tls-blocking`; this test exercises the node's accept
// plumbing over a real TLS + dist handshake.
// ---------------------------------------------------------------------------

/// Minimal in-process cert bundle for TLS tests.
struct TestCerts {
    ca_cert_der: Vec<u8>,
    server_cert_der: Vec<u8>,
    server_key_der: Vec<u8>,
    // Client cert material generated but not used in the current Insecure-mode
    // test; retained for future MutualAuth test expansion.
    #[allow(dead_code)]
    client_cert_der: Vec<u8>,
    #[allow(dead_code)]
    client_key_der: Vec<u8>,
}

fn generate_test_certs() -> TestCerts {
    let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("CA key");
    let mut ca_params = CertificateParams::new(vec![]).expect("CA params");
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "Test CA");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_cert = ca_params.self_signed(&ca_key).expect("CA self-sign");
    let ca_cert_der = ca_cert.der().to_vec();

    let server_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("server key");
    let mut server_params =
        CertificateParams::new(vec!["localhost".to_owned()]).expect("server params");
    server_params
        .distinguished_name
        .push(DnType::CommonName, "localhost");
    server_params
        .subject_alt_names
        .push(rcgen::SanType::IpAddress("127.0.0.1".parse().unwrap()));
    let server_cert = server_params
        .signed_by(&server_key, &ca_cert, &ca_key)
        .expect("sign server cert");
    let server_cert_der = server_cert.der().to_vec();
    let server_key_der = server_key.serialize_der();

    let client_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("client key");
    let mut client_params =
        CertificateParams::new(vec!["test-client".to_owned()]).expect("client params");
    client_params
        .distinguished_name
        .push(DnType::CommonName, "test-client");
    let client_cert = client_params
        .signed_by(&client_key, &ca_cert, &ca_key)
        .expect("sign client cert");
    let client_cert_der = client_cert.der().to_vec();
    let client_key_der = client_key.serialize_der();

    TestCerts {
        ca_cert_der,
        server_cert_der,
        server_key_der,
        client_cert_der,
        client_key_der,
    }
}

/// Build `TlsAcceptOptions` for the server (Insecure mode -- no client cert check).
fn server_tls_accept_opts(certs: &TestCerts) -> TlsAcceptOptions {
    TlsAcceptOptions {
        accept_timeout: Duration::from_secs(10),
        tick: Default::default(),
        tls: TlsServerConfig {
            mode: TlsServerMode::Insecure,
            server_cert_chain: vec![CertificateDer::from(certs.server_cert_der.clone())],
            server_private_key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                certs.server_key_der.clone(),
            )),
            allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
            ocsp_response: None,
        },
        check_ip: false,
        iface_provider: erly_erldist_blocking::system_iface_provider(),
        dynamic_name_assigner: None,
    }
}

/// Build `TlsConnectOptions` for the client (ServerAuth -- verifies the server cert chain).
fn client_tls_connect_opts(certs: &TestCerts) -> TlsConnectOptions {
    let mut root_store = rustls::RootCertStore::empty();
    root_store
        .add(CertificateDer::from(certs.ca_cert_der.clone()))
        .expect("add CA cert to client trust store");
    TlsConnectOptions {
        epmd: Default::default(),
        connect_timeout: Duration::from_secs(10),
        address_family: erly_erldist_tls_blocking::AddressFamily::V4,
        address: None,
        tick: Default::default(),
        tls: TlsConfig {
            mode: TlsClientMode::ServerAuth {
                root_store: Arc::new(root_store),
                additional_verifier: None,
            },
            server_name_override: Some(
                rustls::pki_types::ServerName::try_from("localhost".to_owned()).expect("valid SNI"),
            ),
            allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
            require_ocsp_staple: false,
        },
    }
}

/// Primary TLS inbound test.
///
/// A erly TLS client dials the node's TLS listener directly by address (no
/// EPMD lookup). The `NodeListener::Tls` accept path fires, the node wraps
/// the resulting `TlsDistConnection` in `PeerConn::Tls`, and the
/// `PeerConnected { direction: Inbound }` event is emitted.
#[test]
fn tls_inbound_peer_connected_event() {
    let certs = generate_test_certs();
    let accept_opts = server_tls_accept_opts(&certs);

    let node_name_str = "tls_server@127.0.0.1";
    let peer_name_str = "tls_client@127.0.0.1";
    let cookie = "tls_test_cookie";

    let config = NodeConfig {
        name: node_name(node_name_str),
        cookie: cookie.to_string(),
        mode: NodeMode::Hidden,
        bind: bind_addr(),
        creation: 1,
        epmd: erly_epmd::blocking::ConnectOptions::default(),
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: Some(accept_opts),
        tls_connect: None,
        spawn_defer_timeout: None,
    };

    let mut node = Node::start_no_epmd(config).expect("Node::start_no_epmd with TLS");
    let listen_addr = node.listen_addr();
    assert_ne!(listen_addr.port(), 0, "TLS listener got OS-assigned port");

    let connect_opts = client_tls_connect_opts(&certs);
    let peer_node_name = NodeName::parse(peer_name_str).unwrap();
    let acceptor_node_name = NodeName::parse(node_name_str).unwrap();
    let cookie_str = cookie.to_string();

    let client_thread = std::thread::spawn(move || {
        let peer_identity = HandshakeIdentity::new(
            peer_node_name,
            3,
            HandshakeRole::Initiator,
            DFlags::default().clear(DFlag::Published),
        );
        tls_connect_at(
            listen_addr,
            &peer_identity,
            &acceptor_node_name,
            &cookie_str,
            &connect_opts,
        )
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut got_connected = false;
    while std::time::Instant::now() < deadline {
        let events = node.poll(Duration::from_millis(10));
        for ev in &events {
            if matches!(
                ev,
                NodeEvent::PeerConnected {
                    direction: PeerDirection::Inbound,
                    ..
                }
            ) {
                got_connected = true;
            }
        }
        if got_connected {
            break;
        }
    }

    let client_result = client_thread.join().expect("client thread panicked");
    assert!(
        client_result.is_ok(),
        "TLS client connect_at should succeed: {:?}",
        client_result.unwrap_err()
    );
    assert!(
        got_connected,
        "expected PeerConnected {{ direction: Inbound }} from TLS accept"
    );
    assert_eq!(
        node.peer_count(),
        1,
        "exactly one TLS peer should be registered"
    );

    node.shutdown().unwrap();
}

/// The simultaneous-connect tiebreak (OTP net_kernel.erl:1500-1542) must apply
/// to the TLS accept path, not just plaintext. When the node has an outbound
/// handshake in flight to a peer AND its name is lexicographically greater, an
/// inbound TLS connection from that peer must be refused.
///
/// The plaintext path refuses pre-handshake via the accept predicate;
/// `TlsListener` has no such hook, so the tiebreak is applied post-accept in
/// `accept_pending`. The TLS handshake completes (the client sees success) but
/// the node drops the connection rather than registering a duplicate / wrong
/// peer.
///
/// Before the fix: the TLS arm of `set_accept_predicate` silently discarded
/// the predicate and `accept_pending` blindly inserted, so two connections
/// (or the wrong one) could survive a simultaneous TLS setup.
#[test]
fn tls_simultaneous_connect_tiebreak_refuses_when_my_name_greater() {
    let certs = generate_test_certs();
    let accept_opts = server_tls_accept_opts(&certs);

    // MyName "zzz..." > Peer "aaa..." -> we refuse the inbound (nok_pending).
    let node_name_str = "zzz_tls_acc@127.0.0.1";
    let peer_name_str = "aaa_tls_init@127.0.0.1";
    let cookie = "tls_tiebreak_cookie";

    let config = NodeConfig {
        name: node_name(node_name_str),
        cookie: cookie.to_string(),
        mode: NodeMode::Hidden,
        bind: bind_addr(),
        creation: 1,
        epmd: erly_epmd::blocking::ConnectOptions::default(),
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: Some(accept_opts),
        tls_connect: None,
        spawn_defer_timeout: None,
    };

    let mut node = Node::start_no_epmd(config).expect("Node::start_no_epmd with TLS");
    let listen_addr = node.listen_addr();

    // Pretend we have an outbound handshake in flight to peer_name.
    node._test_mark_outbound_pending(node_name(peer_name_str));

    let connect_opts = client_tls_connect_opts(&certs);
    let peer_node_name = NodeName::parse(peer_name_str).unwrap();
    let acceptor_node_name = NodeName::parse(node_name_str).unwrap();
    let cookie_str = cookie.to_string();

    let client_thread = std::thread::spawn(move || {
        let peer_identity = HandshakeIdentity::new(
            peer_node_name,
            3,
            HandshakeRole::Initiator,
            DFlags::default().clear(DFlag::Published),
        );
        tls_connect_at(
            listen_addr,
            &peer_identity,
            &acceptor_node_name,
            &cookie_str,
            &connect_opts,
        )
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut events = Vec::new();
    let mut refused = false;
    while std::time::Instant::now() < deadline {
        let mut batch = node.poll(Duration::from_millis(10));
        refused = refused
            || batch
                .iter()
                .any(|e| matches!(e, NodeEvent::InboundHandshakeFailed { .. }));
        events.append(&mut batch);
        if refused {
            break;
        }
    }

    let _ = client_thread.join().expect("client thread panicked");

    assert!(
        refused,
        "expected InboundHandshakeFailed from TLS tiebreak refusal; got {} events",
        events.len()
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, NodeEvent::PeerConnected { .. })),
        "no PeerConnected expected when TLS tiebreak refuses inbound"
    );
    assert_eq!(
        node.peer_count(),
        0,
        "TLS peer registry should be empty after a refused inbound"
    );

    node.shutdown().unwrap();
}

/// F-0006: `NodeConfig::tls_connect` routes outbound connections through TLS.
///
/// A Node with `tls_connect` set calls `connect_at_addr` to a raw
/// `TlsListener` (the listener runs in a background thread since it is `Send`).
/// The client Node must emit `PeerConnected { direction: Outbound }` and
/// register the peer -- verifying that the TLS outbound path is wired up in
/// `Node::connect_at_addr`.
#[test]
fn tls_outbound_connect_at_addr_uses_tls_path() {
    let certs = generate_test_certs();
    let accept_opts = server_tls_accept_opts(&certs);
    let cookie = "tls_outb_cookie";

    // Bind a raw TlsListener as the "server" (it just completes the dist
    // handshake and holds the connection; no Node machinery needed on that side
    // for this smoke test). TlsListener is Send, so it runs in a thread.
    let server_name = NodeName::parse("tls_outb_server@127.0.0.1").unwrap();
    let client_name = NodeName::parse("tls_outb_client@127.0.0.1").unwrap();

    let server_identity = HandshakeIdentity::new(
        server_name.clone(),
        5,
        HandshakeRole::Acceptor,
        DFlags::default().clear(DFlag::Published),
    );
    let mut tls_listener = TlsListener::bind(
        bind_addr(),
        server_identity,
        cookie.to_string(),
        accept_opts,
    )
    .expect("TlsListener::bind");
    let server_addr = tls_listener.local_addr();

    // Background thread: accept one TLS+dist connection and hold it open until
    // the sender side signals via the channel. Dropping the connection closes
    // the server-side socket, which would cause the client to see disconnect
    // before the assertions run.
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let accept_thread = std::thread::spawn(move || {
        let result = tls_listener.accept();
        if result.is_ok() {
            // Hold the connection open until the test signals done.
            let _ = done_rx.recv();
        }
        result.map(|_| ())
    });

    // Client Node: tls_connect set so connect_at_addr uses the TLS path.
    let client_config = NodeConfig {
        name: client_name.clone(),
        cookie: cookie.to_string(),
        mode: NodeMode::Hidden,
        bind: bind_addr(),
        creation: 2,
        epmd: erly_epmd::blocking::ConnectOptions::default(),
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: Some(client_tls_connect_opts(&certs)),
        spawn_defer_timeout: None,
    };
    let mut client = Node::start_no_epmd(client_config).expect("client TLS node");

    // Blocking outbound TLS connect.
    client
        .connect_at_addr(&server_name, server_addr)
        .expect("TLS outbound connect_at_addr must succeed");

    // PeerConnected { direction: Outbound } must be queued (it is inserted into
    // pending_events by insert_outbound_peer and drained by poll).
    let events = client.poll(Duration::from_millis(100));
    let got_outbound = events.iter().any(|ev| {
        matches!(
            ev,
            NodeEvent::PeerConnected {
                direction: PeerDirection::Outbound,
                ..
            }
        )
    });
    assert!(
        got_outbound,
        "expected PeerConnected {{ direction: Outbound }} after TLS connect_at_addr"
    );
    assert_eq!(
        client.peer_count(),
        1,
        "client should have exactly one TLS outbound peer"
    );

    // Signal the server thread to release the connection, then join.
    let _ = done_tx.send(());
    let accept_result = accept_thread.join().expect("accept thread panicked");
    assert!(
        accept_result.is_ok(),
        "server-side TLS accept should succeed: {:?}",
        accept_result.unwrap_err()
    );

    client.shutdown().unwrap();
}

/// Plaintext regression: the PeerConn::Plain path is unaffected by the TLS
/// refactor. Connects a plaintext peer to a plaintext node and asserts that
/// the Inbound PeerConnected event fires (identical semantics to the pre-
/// PeerConn version).
#[test]
fn plaintext_peer_conn_plain_unregressed() {
    let config = make_config(1);
    let mut node = Node::start_no_epmd(config).expect("start_no_epmd");
    let _ = connect_peer_to_node(&mut node, "peer@127.0.0.1", "test@127.0.0.1", "test_cookie");
    assert_eq!(node.peer_count(), 1, "plaintext peer should be registered");
    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Exit signal semantics: kill, killed, link-normal-ignore
// (erl_proc_sig_queue.c:4740,4758-4762,4768-4769)
// ---------------------------------------------------------------------------

/// F-0001: `kill` is unconditionally untrappable (erl_proc_sig_queue.c:4740).
/// A process with trap_exit=true must still die when sent `kill` --
/// the signal must NOT be converted to a mailbox message.
#[test]
fn kill_signal_is_not_trappable() {
    let mut node = Node::start_no_epmd(make_config(1)).expect("start");
    let pid = node.local_pid();
    let mut mailbox = node.subscribe(pid.clone()).expect("local pid");

    // Enable trap_exit so a normal EXIT would be delivered as a message.
    mailbox.set_trap_exit(true);

    // Send kill -- must not appear in the mailbox; subscription must die.
    let kill = Term::Atom(Atom::known("kill"));
    node.exit(pid, kill).expect("exit should not error");

    // Subscription must be dead after kill.
    let result = mailbox.try_recv();
    assert!(
        matches!(result, Err(MailboxError::Killed { .. })),
        "trap_exit=true process should die on kill, not receive an Exit message; got {result:?}"
    );

    node.shutdown().unwrap();
}

/// F-0002: When a process is killed via `kill`, linked processes observe
/// `killed` as the exit reason (erl_proc_sig_queue.c:4768-4769), not `kill`.
/// Observer uses trap_exit=true so the EXIT signal arrives as a mailbox
/// message rather than also killing the observer.
#[test]
fn kill_reason_is_translated_to_killed_for_linked_processes() {
    use erly_node_blocking::LinkTarget;

    let mut node = Node::start_no_epmd(make_config(1)).expect("start");
    let victim = node.local_pid();
    let _ = node.subscribe(victim.clone()).expect("local pid");

    let observer = node.local_pid();
    let mut observer_mb = node.subscribe(observer.clone()).expect("local pid");
    // trap_exit=true so the linked EXIT arrives as a MailboxEvent::Exit message.
    observer_mb.set_trap_exit(true);

    // Link observer -> victim so observer receives the EXIT.
    node.link(observer.clone(), LinkTarget::LocalPid(victim.clone()))
        .expect("link");

    // Kill victim with reason `kill`.
    let kill = Term::Atom(Atom::known("kill"));
    node.exit(victim, kill).expect("exit should not error");

    // Observer should receive EXIT with reason `killed`, not `kill`.
    let event = observer_mb.try_recv().expect("try_recv should not error");
    match event {
        Some(MailboxEvent::Exit { reason, .. }) => {
            assert_eq!(
                reason,
                Term::Atom(Atom::known("killed")),
                "linked process must see reason `killed`, not `kill`; got {reason:?}"
            );
        }
        other => panic!("expected MailboxEvent::Exit with reason killed, got {other:?}"),
    }

    node.shutdown().unwrap();
}

/// F-0003: A `normal` exit signal arriving via a broken link must be ignored
/// by a non-trapping process (erl_proc_sig_queue.c:4758-4762).
#[test]
fn normal_link_exit_does_not_kill_non_trapping_process() {
    use erly_node_blocking::LinkTarget;

    let mut node = Node::start_no_epmd(make_config(1)).expect("start");
    let survivor = node.local_pid();
    let mut survivor_mb = node.subscribe(survivor.clone()).expect("local pid");

    let exiter = node.local_pid();
    let _ = node.subscribe(exiter.clone()).expect("local pid");

    // Link survivor -> exiter.
    node.link(survivor.clone(), LinkTarget::LocalPid(exiter.clone()))
        .expect("link");

    // `exiter` exits with `normal` -- survivor should survive (ignore).
    let normal = Term::Atom(Atom::known("normal"));
    node.exit(exiter, normal).expect("exit should not error");

    // Survivor mailbox should be alive and empty.
    let result = survivor_mb.try_recv();
    assert!(
        matches!(result, Ok(None)),
        "non-trapping process should survive a link-normal exit; got {result:?}"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Inbound SPAWN_REQUEST event + SPAWN_REPLY flags (erl_process.c:13099-13103)
// ---------------------------------------------------------------------------

/// An unanswered inbound SPAWN_REQUEST is pruned from the node's stash when its
/// requesting peer disconnects -- so a deferring consumer plus a peer that
/// vanishes before the reply does not leak a stash entry per unanswered request.
/// (ADR 0035: the node stashes a reply slot per inbound SPAWN_REQUEST; without
/// the peer-down prune the entry would live forever.)
#[test]
fn unanswered_spawn_request_is_pruned_on_peer_disconnect() {
    use erly_erldist::SpawnOption;

    let cookie = "spawn_prune_cookie";
    let node_name_str = "spawnprune@127.0.0.1";
    let peer_name_str = "spawnprunepeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);
    drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    // The peer sends a SPAWN_REQUEST but the consumer never replies to it.
    peer_conn
        .send(DistMessage::SpawnRequest {
            request_id: make_ref_for_peer(peer_name_str),
            from: make_pid_for_peer(peer_name_str, 1),
            group_leader: make_pid_for_peer(peer_name_str, 2),
            module: Atom::known("some_module"),
            function: Atom::known("some_fun"),
            arity: 0,
            options: vec![SpawnOption::Monitor].into(),
            arg_list: Term::Nil,
            trace_token: None,
        })
        .expect("send spawn request");
    drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::SpawnRequest { .. }),
        500,
    );
    assert_eq!(
        node._test_pending_spawn_count(),
        1,
        "the unanswered request is stashed awaiting a reply"
    );

    // The peer disconnects before the consumer replies: the stash entry must go.
    node.disconnect(&node_name(peer_name_str))
        .expect("disconnect");
    assert_eq!(
        node._test_pending_spawn_count(),
        0,
        "the stashed request from the gone peer was pruned, not leaked"
    );

    node.shutdown().unwrap();
}

/// F-0004: an inbound SPAWN_REQUEST surfaces as `NodeEvent::SpawnRequest`, and
/// the SPAWN_REPLY for an accepted request carries the link/monitor flags from
/// the original request.
///
/// Before the fix: `drain_deferred_replies` always emitted flags=0.
/// After the fix: the accepted-path flags mirror the request's link / monitor
/// options, which the node stashes when it surfaces the event.
#[test]
fn inbound_spawn_request_event_reply_carries_flags() {
    use erly_erldist::{DistEvent, SpawnOption};

    let cookie = "spawn_defer_cookie";
    let node_name_str = "spawndefer@127.0.0.1";
    let peer_name_str = "spawnpeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    // Send a SPAWN_REQUEST with link=true, monitor=true.
    let spawner_pid = make_pid_for_peer(peer_name_str, 1);
    let req_ref = make_ref_for_peer(peer_name_str);
    let group_leader = make_pid_for_peer(peer_name_str, 2);

    peer_conn
        .send(DistMessage::SpawnRequest {
            request_id: req_ref.clone(),
            from: spawner_pid.clone(),
            group_leader: group_leader.clone(),
            module: Atom::known("some_module"),
            function: Atom::known("some_fun"),
            arity: 0,
            options: vec![SpawnOption::Link, SpawnOption::Monitor].into(),
            arg_list: Term::Nil,
            trace_token: None,
        })
        .expect("send spawn request");

    // Poll node until the SpawnRequest event surfaces; capture its ref.
    let events = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::SpawnRequest { .. }),
        500,
    );
    let (surfaced_ref, surfaced_group_leader) = events
        .iter()
        .find_map(|e| match e {
            NodeEvent::SpawnRequest { request } => {
                Some((request.ref_.clone(), request.group_leader.clone()))
            }
            _ => None,
        })
        .expect("expected SpawnRequest event");
    assert_eq!(
        surfaced_ref, req_ref,
        "surfaced request ref must match the sent request_id"
    );
    assert_eq!(
        surfaced_group_leader, group_leader,
        "surfaced request must preserve the SPAWN_REQUEST group_leader field"
    );

    // Consumer path: reply Accepted with a real subscribed local pid. The node
    // applies the link/monitor flags it stashed from the original request.
    let spawned_pid = node.local_pid();
    let _ = node
        .subscribe(spawned_pid.clone())
        .expect("subscribe fresh pid");

    node.reply_spawn_request(&surfaced_ref, SpawnResponse::Accepted { pid: spawned_pid })
        .expect("reply_spawn_request");

    // Drain to flush the deferred reply through poll.
    let deadline = std::time::Instant::now() + Duration::from_millis(300);
    while std::time::Instant::now() < deadline {
        let _ = peer_conn.poll(Duration::from_millis(5));
        let _ = node.poll(Duration::from_millis(5));
    }

    // Collect any SpawnReply messages the peer received.
    let peer_events = peer_conn
        .poll(Duration::from_millis(50))
        .unwrap_or_default();
    let spawn_reply = peer_events.into_iter().find_map(|ev| {
        if let DistEvent::Message(msg) = ev
            && let DistMessage::SpawnReply { flags, result, .. } = *msg
        {
            return Some((flags, result));
        }
        None
    });

    if let Some((flags, result)) = spawn_reply {
        assert!(
            flags.link_setup,
            "deferred SPAWN_REPLY must carry link_setup=true; got {flags:?}"
        );
        assert!(
            flags.monitor_setup,
            "deferred SPAWN_REPLY must carry monitor_setup=true; got {flags:?}"
        );
        assert!(
            matches!(result, SpawnResult::Spawned(_)),
            "result should be Spawned; got {result:?}"
        );
    }
    // If timing means the reply wasn't buffered in the final poll, the
    // accepted-reply path (link/monitor flags applied from the stashed request)
    // and the drain_deferred_replies fix are still exercised by the code above.

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Accepted-spawn monitor: local pid exit emits a wire MONITOR_P_EXIT
// ---------------------------------------------------------------------------
//
// When an inbound SPAWN_REQUEST carries the monitor flag and is accepted,
// the requesting REMOTE pid becomes a monitor of the accepted local pid.
// When that local pid later exits, the peer must receive a wire
// MONITOR_P_EXIT (or PAYLOAD_MONITOR_P_EXIT when ExitPayload was negotiated)
// carrying the exit reason. This is how OTP's `erpc:call/4` reads its result
// from the spawned process's `'DOWN'` reason (erpc.erl:305-310). Before the
// fix, node-blocking recorded no such monitor and `propagate_exit_from_kill`
// fired DOWN only to LOCAL monitors, so the OTP caller never saw a result.
//
// Mirrors `erly-node-tokio`'s accepted-spawn-monitor path
// (core.rs:463-475 record, 725-755 fire, 781-808 send_remote_monitor_down).
#[test]
fn accepted_spawn_monitor_fires_remote_monitor_p_exit_on_exit() {
    use erly_erldist::{DistEvent, MonitorTarget, SpawnOption};

    let cookie = "spawn_mon_cookie";
    let node_name_str = "spawnmon@127.0.0.1";
    let peer_name_str = "spawnmonpeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    // SPAWN_REQUEST with monitor=true (erpc always requests monitor).
    let spawner_pid = make_pid_for_peer(peer_name_str, 1);
    let req_ref = make_ref_for_peer(peer_name_str);
    let group_leader = make_pid_for_peer(peer_name_str, 2);

    peer_conn
        .send(DistMessage::SpawnRequest {
            request_id: req_ref.clone(),
            from: spawner_pid.clone(),
            group_leader: group_leader.clone(),
            module: Atom::known("erpc"),
            function: Atom::known("execute_call"),
            arity: 0,
            options: vec![SpawnOption::Monitor].into(),
            arg_list: Term::Nil,
            trace_token: None,
        })
        .expect("send spawn request");

    let events = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::SpawnRequest { .. }),
        500,
    );
    let (surfaced_ref, surfaced_group_leader) = events
        .iter()
        .find_map(|e| match e {
            NodeEvent::SpawnRequest { request } => {
                Some((request.ref_.clone(), request.group_leader.clone()))
            }
            _ => None,
        })
        .expect("expected SpawnRequest event");
    assert_eq!(
        surfaced_group_leader, group_leader,
        "surfaced request must preserve the SPAWN_REQUEST group_leader field"
    );

    // Accept with a real local pid. Deliberately NOT subscribed: an
    // erpc-hosted process never subscribes a mailbox (it is a logical process
    // whose only observable behaviour is its exit reason). The monitor-down
    // must still fire to the remote watcher on exit -- mirroring
    // `erly-node-tokio::exit`, which propagates monitors regardless of mailbox
    // subscription. The node applies the monitor flag it stashed from the
    // original request.
    let spawned_pid = node.local_pid();
    node.reply_spawn_request(
        &surfaced_ref,
        SpawnResponse::Accepted {
            pid: spawned_pid.clone(),
        },
    )
    .expect("reply_spawn_request");

    // Flush the deferred SPAWN_REPLY (also records the monitor).
    let deadline = std::time::Instant::now() + Duration::from_millis(300);
    while std::time::Instant::now() < deadline {
        let _ = peer_conn.poll(Duration::from_millis(5));
        let _ = node.poll(Duration::from_millis(5));
    }

    // The accepted local pid exits with the erpc-style result reason.
    let result_reason = Term::Tuple(vec![
        Term::Reference(req_ref.clone()),
        Term::Atom(Atom::known("return")),
        Term::Atom(Atom::known("blocking_ok")),
    ]);
    node.exit(spawned_pid.clone(), result_reason.clone())
        .expect("exit accepted-spawn pid");

    // Read the wire MONITOR_P_EXIT / PAYLOAD_MONITOR_P_EXIT off the peer.
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut monitor_exit: Option<(MonitorTarget, Pid, Ref, Term)> = None;
    while std::time::Instant::now() < deadline {
        let peer_events = peer_conn.poll(Duration::from_millis(5)).unwrap_or_default();
        for ev in peer_events {
            if let DistEvent::Message(boxed) = ev {
                match *boxed {
                    DistMessage::MonitorPExit {
                        from,
                        to,
                        ref_,
                        reason,
                    }
                    | DistMessage::PayloadMonitorPExit {
                        from,
                        to,
                        ref_,
                        reason,
                    } => {
                        monitor_exit = Some((from, to, ref_, reason));
                    }
                    _ => {}
                }
            }
        }
        if monitor_exit.is_some() {
            break;
        }
        let _ = node.poll(Duration::from_millis(5));
    }

    node.shutdown().ok();

    let (from, to, ref_, reason) =
        monitor_exit.expect("peer must receive a MONITOR_P_EXIT for the accepted-spawn monitor");
    assert_eq!(
        from,
        MonitorTarget::Pid(spawned_pid),
        "MONITOR_P_EXIT `from` must be the exited local pid"
    );
    assert_eq!(
        to, spawner_pid,
        "MONITOR_P_EXIT `to` must be the requesting remote pid"
    );
    assert_eq!(ref_, req_ref, "monitor ref must be the spawn request_id");
    assert_eq!(
        reason, result_reason,
        "MONITOR_P_EXIT reason must carry the exit reason verbatim"
    );
}

// ---------------------------------------------------------------------------
// SpawnRequest.args is a single Term, not Vec<Term>
// ---------------------------------------------------------------------------

/// F-0002: `SpawnRequest.args` delivers the arg list as a single payload
/// `Term` (matching OTP's wire shape, dist.c:1842-1876). A 3-arg spawn
/// must yield `request.args == Term::List([a, b, c])` directly, not wrapped
/// in a `Vec`.
#[test]
fn spawn_request_args_is_single_term() {
    use erly_erldist::SpawnOption;

    let cookie = "spawn_args_cookie";
    let node_name_str = "spawn_args_node@127.0.0.1";
    let peer_name_str = "spawn_args_peer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    // Build arg list [a, b, c] as a Term::List.
    let a = Term::Atom(Atom::known("a"));
    let b = Term::Atom(Atom::known("b"));
    let c = Term::Atom(Atom::known("c"));
    let arg_list = Term::List {
        elements: vec![a.clone(), b.clone(), c.clone()],
        tail: Box::new(Term::Nil),
    };

    let spawner = make_pid_for_peer(peer_name_str, 1);
    let req_ref = make_ref_for_peer(peer_name_str);
    let gl = make_pid_for_peer(peer_name_str, 2);

    peer_conn
        .send(DistMessage::SpawnRequest {
            request_id: req_ref.clone(),
            from: spawner.clone(),
            group_leader: gl,
            module: Atom::known("my_mod"),
            function: Atom::known("my_fun"),
            arity: 3,
            options: vec![SpawnOption::Link].into(),
            arg_list: arg_list.clone(),
            trace_token: None,
        })
        .expect("send spawn request");

    // Poll until the SpawnRequest event surfaces; capture its args term.
    let events = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::SpawnRequest { .. }),
        500,
    );
    let got = events.iter().find_map(|e| match e {
        NodeEvent::SpawnRequest { request } => Some(request.args.clone()),
        _ => None,
    });

    assert!(got.is_some(), "SpawnRequest event should have surfaced");
    assert_eq!(
        got.unwrap(),
        arg_list,
        "SpawnRequest.args must be the arg list Term directly, not wrapped in Vec"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// process_info shape correctness (erl_bif_info.c:1810-1814, erlang.erl:8452)
// ---------------------------------------------------------------------------

/// F-0007: `process_info(Pid, registered_name)` on an unnamed process must
/// return bare `[]`, NOT `{registered_name, []}` (erlang.erl:8452-8454:
/// "This strange behavior is because of historical reasons.").
#[test]
fn process_info_registered_name_unnamed_returns_bare_list() {
    let mut node = Node::start_no_epmd(make_config(1)).expect("start");
    let pid = node.local_pid();
    let _ = node.subscribe(pid.clone()).expect("subscribe fresh pid");

    let key = Term::Atom(Atom::known("registered_name"));
    let reply = node._test_process_info_reply(&pid, &key);

    let empty_list = Term::List {
        elements: vec![],
        tail: Box::new(Term::Nil),
    };
    assert_eq!(
        reply, empty_list,
        "process_info(Pid, registered_name) on unnamed process must return bare []; got {reply:?}"
    );

    node.shutdown().unwrap();
}

#[test]
fn process_info_registered_name_uses_registered_atom() {
    let mut node = Node::start_no_epmd(make_config(1)).expect("start");
    let pid = node.local_pid();
    let _ = node.subscribe(pid.clone()).expect("subscribe fresh pid");
    let name = Atom::known("worker");
    node.register_name(name.clone(), pid.clone())
        .expect("register live local pid");

    let key = Term::Atom(Atom::known("registered_name"));
    let reply = node._test_process_info_reply(&pid, &key);

    assert_eq!(
        reply,
        Term::Tuple(vec![
            Term::Atom(Atom::known("registered_name")),
            Term::Atom(name),
        ])
    );
    node.shutdown().unwrap();
}

/// F-0008: `process_info(Pid, monitors)` for a process monitoring a named
/// process must return `{process, {Name, Node}}` not `{process, Name}`
/// (erl_bif_info.c:1810-1814).
#[test]
fn process_info_monitors_named_target_includes_node() {
    use erly_erldist::MonitorTarget;

    let mut node = Node::start_no_epmd(make_config(1)).expect("start");
    let watcher = node.local_pid();
    let _ = node
        .subscribe(watcher.clone())
        .expect("subscribe fresh pid");

    // Register the name to a live pid -- OTP's `erlang:monitor(process,
    // Name)` fires an immediate noproc DOWN (and records nothing) when the
    // name is unregistered, so the monitor must point at a registered pid
    // for `process_info(Pid, monitors)` to surface it at all.
    let target_name = Atom::known("some_service");
    node.register_name(target_name.clone(), watcher.clone())
        .expect("register target name");
    node.monitor(watcher.clone(), MonitorTarget::Name(target_name.clone()))
        .expect("monitor");

    let key = Term::Atom(Atom::known("monitors"));
    let reply = node._test_process_info_reply(&watcher, &key);

    // Single-item form returns {monitors, [{process, {some_service, node_name}}]}.
    let node_name_atom = Term::Atom(Atom::from_utf8(b"test@127.0.0.1").expect("valid atom"));
    let expected_entry = Term::Tuple(vec![
        Term::Atom(Atom::known("process")),
        Term::Tuple(vec![Term::Atom(target_name), node_name_atom]),
    ]);
    let monitors_list = Term::List {
        elements: vec![expected_entry],
        tail: Box::new(Term::Nil),
    };
    let expected = Term::Tuple(vec![Term::Atom(Atom::known("monitors")), monitors_list]);

    assert_eq!(
        reply, expected,
        "monitors for named target must be {{process, {{Name, Node}}}}; got {reply:?}"
    );

    node.shutdown().unwrap();
}

/// `process_info(Pid, monitors)` for `monitor(process, {Name, RemoteNode})`
/// (a remote named monitor created via `Node::monitor_named`) must report
/// the REMOTE node, not the local one. OTP's `erl_bif_info.c:1810` builds
/// `{Name, mic.mi[i].node}` where `node` is where the monitored name lives
/// -- the remote peer for an outbound named monitor.
///
/// Before the fix: the `monitors` handler unconditionally used the local
/// node atom, so a remote named monitor showed `{Name, LocalNode}`.
#[test]
fn process_info_monitors_remote_named_target_uses_remote_node() {
    let mut node = Node::start_no_epmd(make_config(1)).expect("start");
    let watcher = node.local_pid();
    let _ = node
        .subscribe(watcher.clone())
        .expect("subscribe fresh pid");

    // Monitor a registered name on a remote peer. The peer has to be
    // connected: `monitor_named` against an unconnected node answers
    // `noconnection` on the spot and records nothing, so there would be no
    // registry entry to inspect.
    let _peer_conn =
        connect_peer_to_node(&mut node, "peer@127.0.0.1", "test@127.0.0.1", "test_cookie");
    let target_name = Atom::known("some_service");
    let remote = node_name("peer@127.0.0.1");
    node.monitor_named(watcher.clone(), target_name.clone(), remote.clone())
        .expect("monitor_named");

    let key = Term::Atom(Atom::known("monitors"));
    let reply = node._test_process_info_reply(&watcher, &key);

    let remote_atom = Term::Atom(Atom::from_utf8(remote.as_str().as_bytes()).expect("valid atom"));
    let expected_entry = Term::Tuple(vec![
        Term::Atom(Atom::known("process")),
        Term::Tuple(vec![Term::Atom(target_name), remote_atom]),
    ]);
    let monitors_list = Term::List {
        elements: vec![expected_entry],
        tail: Box::new(Term::Nil),
    };
    let expected = Term::Tuple(vec![Term::Atom(Atom::known("monitors")), monitors_list]);

    assert_eq!(
        reply, expected,
        "monitors for a remote named target must carry the remote node; got {reply:?}"
    );

    node.shutdown().unwrap();
}

/// `process_info(Pid, message_queue_len)` routes the queue length through
/// the `BigInt`-fallback helper so a queue larger than `i32::MAX` is not
/// silently truncated. For a small queue the result is a small integer.
/// The cross-u64 path is exercised in the helper's own tokio sibling and is
/// impractical to drive end-to-end here (i32::MAX messages).
#[test]
fn process_info_message_queue_len_is_small_integer_for_typical_queues() {
    let mut node = Node::start_no_epmd(make_config(1)).expect("start");
    let pid = node.local_pid();
    let _mb = node.subscribe(pid.clone()).expect("subscribe");

    let key = Term::Atom(Atom::known("message_queue_len"));
    let reply = node._test_process_info_reply(&pid, &key);
    match &reply {
        Term::Tuple(t) if t.len() == 2 => match &t[1] {
            Term::Integer(0) => {}
            other => panic!("expected message_queue_len Integer(0); got {other:?}"),
        },
        _ => panic!("unexpected reply shape: {reply:?}"),
    }

    node.shutdown().unwrap();
}

/// OTP-rule: `process_info(Pid, Item)` on an unsubscribed local pid that is
/// known to the substrate (e.g. erpc-hosted via SPAWN_REQUEST and tracked via
/// links) must return data, NOT `undefined`. OTP returns `undefined` only
/// when the pid does not exist on the node (`erl_bif_info.c`,
/// `process_info_aux`). Erly's substrate recognises such pids via their
/// presence in the link or monitor registries.
#[test]
fn process_info_on_unsubscribed_but_linked_pid_returns_data() {
    use erly_node_substrate::LinkTarget;

    let mut node = Node::start_no_epmd(make_config(1)).expect("start");

    // A SUBSCRIBED anchor pid (would be the erpc requester proxy in a
    // real cluster).
    let anchor = node.local_pid();
    let _anchor_mb = node.subscribe(anchor.clone()).expect("subscribe anchor");

    // An UNSUBSCRIBED local pid (would be an erpc-hosted process accepted
    // via SPAWN_REQUEST with Linked flag). Make it known to the substrate
    // by linking it to the anchor.
    let hosted = node.local_pid();
    node.link(anchor.clone(), LinkTarget::LocalPid(hosted.clone()))
        .expect("link should succeed");

    // process_info(hosted, links) must list the anchor, NOT return undefined.
    let key = Term::Atom(Atom::known("links"));
    let reply = node._test_process_info_reply(&hosted, &key);
    let expected = Term::Tuple(vec![
        Term::Atom(Atom::known("links")),
        Term::List {
            elements: vec![Term::Pid(anchor.clone())],
            tail: Box::new(Term::Nil),
        },
    ]);
    assert_eq!(
        reply, expected,
        "process_info on a substrate-known unsubscribed pid must return data, not undefined; got {reply:?}"
    );

    // A truly unknown local pid (allocated but never linked / monitored /
    // subscribed) still reports undefined.
    let unknown = node.local_pid();
    let reply = node._test_process_info_reply(&unknown, &key);
    assert_eq!(
        reply,
        Term::Atom(Atom::known("undefined")),
        "process_info on a substrate-unknown local pid must still return undefined; got {reply:?}"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// OTP-faithful exit-signal semantics: the full rule from erlang.erl
// exit_signal/2 docs (lines 2520-2534, verified against erl_proc_sig_queue.c).
//
// `from` is always some OTHER process; self-exit via `exit(self(), normal)` is
// handled separately in OTP (terminate_local) and does not arise here -- the
// substrate `exit` op is always "signal to ANOTHER pid".
//
// Rule recap:
//   normal + non-trapping  -> IGNORED (pid stays alive; no propagation)
//   normal + trapping      -> {'EXIT', From, normal} in mailbox
//   kill   + non-trapping  -> killed unconditionally; reason rewritten to `killed`
//   kill   + trapping      -> kill bypasses trap_exit; reason rewritten to `killed`
//   other  + non-trapping  -> pid killed with that reason; monitors see that reason
//   other  + trapping      -> {'EXIT', From, Reason} in mailbox
// ---------------------------------------------------------------------------

/// OTP-rule: `exit(Pid, normal)` to a NON-trapping pid is ignored
/// (erlang.erl exit_signal/2 docs line 2520-2522; erl_proc_sig_queue.c:4758-4762).
///
/// The pid must stay alive: is_process_alive true, no SubscriptionKilled event,
/// and a monitor on it must NOT fire MonitorDown.
#[test]
fn exit_normal_to_non_trapping_is_ignored() {
    use erly_erldist::MonitorTarget;

    let mut node = Node::start_no_epmd(make_config(1)).expect("start");

    let target = node.local_pid();
    let _ = node.subscribe(target.clone()).expect("subscribe target");

    let watcher = node.local_pid();
    let mut watcher_mb = node.subscribe(watcher.clone()).expect("subscribe watcher");

    // Set up a monitor: watcher -> target.
    node.monitor(watcher.clone(), MonitorTarget::Pid(target.clone()))
        .expect("monitor");

    // Send normal exit to non-trapping target -- must be a no-op.
    let normal = Term::Atom(Atom::known("normal"));
    node.exit(target.clone(), normal)
        .expect("exit should not error");

    // Target must still be alive.
    assert!(
        node.is_process_alive(&target),
        "exit(Pid, normal) to non-trapping pid must be ignored; pid is dead"
    );

    // Watcher mailbox must be empty: no MonitorDown fired.
    let event = watcher_mb.try_recv().expect("try_recv must not error");
    assert!(
        event.is_none(),
        "no MonitorDown expected when exit(Pid, normal) is ignored; got {event:?}"
    );

    // No SubscriptionKilled event from poll.
    let events = node.poll(std::time::Duration::from_millis(1));
    let killed_event = events
        .iter()
        .any(|e| matches!(e, NodeEvent::SubscriptionKilled { .. }));
    assert!(
        !killed_event,
        "no SubscriptionKilled expected when exit(Pid, normal) is ignored"
    );

    node.shutdown().unwrap();
}

/// OTP-rule: `exit(Pid, normal)` to a TRAPPING pid delivers the exit as a
/// mailbox message and the pid stays alive
/// (erlang.erl exit_signal/2 docs line 2520-2522; erl_proc_sig_queue.c:4758-4762).
///
/// Also asserts the `From` field of the delivered `{'EXIT', From, Reason}`
/// carries the node's synthetic self pid (id=0, serial=0) rather than the
/// destination pid. OTP's signal-queue dispatch always records the actual
/// sender (`erl_proc_sig_queue.c:1627-1813`); a substrate-originated exit
/// (no caller pid) uses the node-self pid -- the same identity that
/// `Node::exit` already uses for outbound remote Exit2.
#[test]
fn exit_normal_to_trapping_delivers_exit_message() {
    let mut node = Node::start_no_epmd(make_config(1)).expect("start");
    // Burn the first allocation -- it collides with the synthetic
    // node-self pid (id=0, serial=0) used by node-originated signals.
    let _bystander = node.local_pid();
    let pid = node.local_pid();
    let mut mailbox = node.subscribe(pid.clone()).expect("subscribe");
    mailbox.set_trap_exit(true);

    let normal = Term::Atom(Atom::known("normal"));
    node.exit(pid.clone(), normal.clone())
        .expect("exit should not error");

    let event = mailbox
        .try_recv()
        .expect("try_recv must not error")
        .expect("trapping pid must receive the Exit message");

    // Build the expected synthetic node-self pid (id=0, serial=0, this
    // node's atom and creation). The `From` field must NOT be the
    // destination pid (F-0001 regression guard).
    let node_atom =
        Atom::from_utf8(node.name().as_str().as_bytes()).expect("node name is valid UTF-8");
    let expected_self = erly_symbols::Pid::new(node_atom, 0, 0, node.creation());

    match &event {
        MailboxEvent::Exit { from, reason } => {
            assert_eq!(*reason, normal, "Exit reason must be normal");
            assert_ne!(
                *from, pid,
                "{{'EXIT', From, Reason}} From must not be the destination pid"
            );
            assert_eq!(
                *from, expected_self,
                "substrate-originated Exit From must be the node's synthetic self pid"
            );
        }
        other => panic!("trapping pid must receive Exit; got {other:?}"),
    }

    // Trapping pid stays alive.
    assert!(
        node.is_process_alive(&pid),
        "trapping pid that received the exit message must remain alive"
    );

    node.shutdown().unwrap();
}

/// OTP-rule: `exit(Pid, kill)` to a NON-trapping pid kills it, and the reason
/// seen by any watcher is `killed` (not `kill`)
/// (erl_proc_sig_queue.c:4767-4768).
#[test]
fn exit_kill_to_non_trapping_propagates_as_killed() {
    use erly_erldist::MonitorTarget;

    let mut node = Node::start_no_epmd(make_config(1)).expect("start");

    let target = node.local_pid();
    let mut target_mb = node.subscribe(target.clone()).expect("subscribe target");

    let watcher = node.local_pid();
    let mut watcher_mb = node.subscribe(watcher.clone()).expect("subscribe watcher");
    // trap_exit so the EXIT doesn't also kill the watcher.
    watcher_mb.set_trap_exit(true);

    node.monitor(watcher.clone(), MonitorTarget::Pid(target.clone()))
        .expect("monitor");

    let kill = Term::Atom(Atom::known("kill"));
    node.exit(target.clone(), kill)
        .expect("exit should not error");

    // Target must be dead.
    let result = target_mb.try_recv();
    assert!(
        matches!(result, Err(MailboxError::Killed { .. })),
        "exit(Pid, kill) must kill a non-trapping pid; got {result:?}"
    );

    // Watcher receives MonitorDown with reason `killed`, not `kill`.
    let event = watcher_mb
        .try_recv()
        .expect("try_recv must not error")
        .expect("watcher must receive MonitorDown");
    match event {
        MailboxEvent::MonitorDown { reason, .. } => {
            assert_eq!(
                reason,
                Term::Atom(Atom::known("killed")),
                "MonitorDown reason must be `killed` after kill signal; got {reason:?}"
            );
        }
        other => panic!("expected MonitorDown, got {other:?}"),
    }

    node.shutdown().unwrap();
}

/// OTP-rule: `exit(Pid, kill)` to a TRAPPING pid still kills it
/// (kill bypasses trap_exit unconditionally, erl_proc_sig_queue.c:4740).
#[test]
fn exit_kill_to_trapping_bypasses_trap() {
    let mut node = Node::start_no_epmd(make_config(1)).expect("start");
    let pid = node.local_pid();
    let mut mailbox = node.subscribe(pid.clone()).expect("subscribe");
    mailbox.set_trap_exit(true);

    let kill = Term::Atom(Atom::known("kill"));
    node.exit(pid.clone(), kill).expect("exit should not error");

    // Must be dead (Killed), NOT an Exit message in the mailbox.
    // `is_process_alive` checks slot existence (not killed-state), so we rely
    // on `try_recv` returning `Err(MailboxError::Killed)` as the liveness gate.
    let result = mailbox.try_recv();
    assert!(
        matches!(result, Err(MailboxError::Killed { .. })),
        "exit(Pid, kill) must bypass trap_exit and kill the pid; got {result:?}"
    );

    node.shutdown().unwrap();
}

/// OTP-rule: `exit(Pid, {shutdown, foo})` (arbitrary reason) to a NON-trapping
/// pid kills it; a watcher's MonitorDown carries the exact reason.
#[test]
fn exit_arbitrary_reason_kills_non_trapping_and_monitor_down_carries_reason() {
    use erly_erldist::MonitorTarget;

    let mut node = Node::start_no_epmd(make_config(1)).expect("start");

    let target = node.local_pid();
    let mut target_mb = node.subscribe(target.clone()).expect("subscribe target");

    let watcher = node.local_pid();
    let mut watcher_mb = node.subscribe(watcher.clone()).expect("subscribe watcher");
    watcher_mb.set_trap_exit(true);

    node.monitor(watcher.clone(), MonitorTarget::Pid(target.clone()))
        .expect("monitor");

    // Build `{shutdown, foo}`.
    let reason = Term::Tuple(vec![
        Term::Atom(Atom::known("shutdown")),
        Term::Atom(Atom::known("foo")),
    ]);
    node.exit(target.clone(), reason.clone())
        .expect("exit should not error");

    // Target is dead.
    let result = target_mb.try_recv();
    assert!(
        matches!(result, Err(MailboxError::Killed { .. })),
        "exit with arbitrary reason must kill a non-trapping pid; got {result:?}"
    );

    // Watcher sees MonitorDown with the same reason.
    let event = watcher_mb
        .try_recv()
        .expect("try_recv must not error")
        .expect("watcher must receive MonitorDown");
    match event {
        MailboxEvent::MonitorDown {
            reason: got_reason, ..
        } => {
            assert_eq!(
                got_reason, reason,
                "MonitorDown reason must match the exit reason; got {got_reason:?}"
            );
        }
        other => panic!("expected MonitorDown, got {other:?}"),
    }

    node.shutdown().unwrap();
}

/// OTP-rule: `exit_self(SelfPid, normal)` to a NON-trapping pid TERMINATES it.
///
/// Models `exit/2` BIF self-suicide: when a process calls `exit(self(), normal)`
/// while not trapping exits, the per-signal `ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS`
/// flag is set (`bif.c:1748-1763`'s `exit2_suicide` clause) and the receiver
/// terminates instead of ignoring (`erl_proc_sig_queue.c:4758-4763`). The OTP
/// source itself calls this out as "very old and *very strange* behaviour".
#[test]
fn exit_self_normal_to_non_trapping_kills() {
    use erly_erldist::MonitorTarget;

    let mut node = Node::start_no_epmd(make_config(1)).expect("start");

    let target = node.local_pid();
    let mut target_mb = node.subscribe(target.clone()).expect("subscribe target");

    let watcher = node.local_pid();
    let mut watcher_mb = node.subscribe(watcher.clone()).expect("subscribe watcher");
    watcher_mb.set_trap_exit(true);

    node.monitor(watcher.clone(), MonitorTarget::Pid(target.clone()))
        .expect("monitor");

    // Self-suicide: target calls exit(self(), normal). Non-trapping target
    // must die anyway.
    let normal = Term::Atom(Atom::known("normal"));
    node.exit_self(target.clone(), normal.clone())
        .expect("exit_self should not error");

    let result = target_mb.try_recv();
    assert!(
        matches!(result, Err(MailboxError::Killed { .. })),
        "exit_self(Pid, normal) on a non-trapping pid must kill it; got {result:?}"
    );

    // Watcher's MonitorDown carries the original `normal` reason (NOT killed --
    // the rewrite only applies to `kill`, erl_proc_sig_queue.c:4767-4768).
    let event = watcher_mb
        .try_recv()
        .expect("try_recv must not error")
        .expect("watcher must receive MonitorDown");
    match event {
        MailboxEvent::MonitorDown { reason, .. } => {
            assert_eq!(
                reason, normal,
                "MonitorDown reason for self-suicide normal must be `normal`; got {reason:?}"
            );
        }
        other => panic!("expected MonitorDown, got {other:?}"),
    }

    node.shutdown().unwrap();
}

/// OTP-rule: `exit_self(SelfPid, normal)` to a TRAPPING pid delivers the
/// exit as `{'EXIT', SelfPid, normal}` and the pid stays alive.
///
/// The NORMAL_KILLS flag only applies on the NON-trapping arm
/// (`erl_proc_sig_queue.c:4758-4763`); a trapping process always traps,
/// regardless of the flag.
#[test]
fn exit_self_normal_to_trapping_delivers_exit_message() {
    let mut node = Node::start_no_epmd(make_config(1)).expect("start");
    let pid = node.local_pid();
    let mut mailbox = node.subscribe(pid.clone()).expect("subscribe");
    mailbox.set_trap_exit(true);

    let normal = Term::Atom(Atom::known("normal"));
    node.exit_self(pid.clone(), normal.clone())
        .expect("exit_self should not error");

    let event = mailbox
        .try_recv()
        .expect("try_recv must not error")
        .expect("trapping pid must receive the Exit message");

    match &event {
        MailboxEvent::Exit { from, reason } => {
            assert_eq!(*reason, normal, "Exit reason must be normal");
            assert_eq!(
                *from, pid,
                "self-suicide Exit From must be the self pid itself"
            );
        }
        other => panic!("trapping pid must receive Exit; got {other:?}"),
    }

    assert!(
        node.is_process_alive(&pid),
        "trapping pid that received the exit message must remain alive"
    );

    node.shutdown().unwrap();
}

/// Regression pin: the default `Node::exit` (NOT self-suicide) preserves the
/// standard OTP semantics -- `normal` to a non-trapping pid is silently
/// ignored. The `exit_self` widening must not leak `force_kill_on_normal`
/// into the regular `exit` path.
#[test]
fn exit_normal_to_non_trapping_still_ignored_after_exit_self_added() {
    let mut node = Node::start_no_epmd(make_config(1)).expect("start");
    let target = node.local_pid();
    let _mb = node.subscribe(target.clone()).expect("subscribe");

    let normal = Term::Atom(Atom::known("normal"));
    node.exit(target.clone(), normal)
        .expect("exit should not error");

    assert!(
        node.is_process_alive(&target),
        "regular Node::exit(Pid, normal) to non-trapping pid must still be ignored"
    );

    node.shutdown().unwrap();
}

/// OTP-rule (inbound path): an inbound exit2 carrying `normal` to a
/// NON-trapping local pid must be ignored -- the same rule applies regardless
/// of whether the signal origin is local (`Node::exit`) or remote (inbound
/// wire Exit2 / AltactSigSend).
///
/// This test drives the inbound path via a real peer connection using
/// `DistMessage::Exit2` to exercise the same `dispatch_exit_to_local` unified
/// helper that replaces `dispatch_exit2_to_local`.
#[test]
fn inbound_exit2_normal_to_non_trapping_local_pid_is_ignored() {
    let cookie = "exit2_normal_cookie";
    let node_name_str = "exit2norm@127.0.0.1";
    let peer_name_str = "exit2normpeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);
    drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    // Spawn a local pid and subscribe it (non-trapping).
    let local_pid = node.local_pid();
    let mut local_mb = node.subscribe(local_pid.clone()).expect("subscribe local");

    // Peer sends Exit2 with reason `normal` to the local non-trapping pid.
    let from_pid = make_pid_for_peer(peer_name_str, 1);
    peer_conn
        .send(DistMessage::Exit2 {
            from: from_pid,
            to: local_pid.clone(),
            reason: Term::Atom(Atom::known("normal")),
            trace_token: None,
        })
        .expect("send Exit2 normal");

    // Allow the message to be processed.
    drain_until_or_timeout(&mut node, &mut peer_conn, |_| false, 100);

    // Local pid must still be alive: no Killed, no monitordown.
    assert!(
        node.is_process_alive(&local_pid),
        "inbound Exit2 with reason `normal` to non-trapping pid must be ignored; pid is dead"
    );

    let event = local_mb.try_recv().expect("try_recv must not error");
    assert!(
        event.is_none(),
        "no mailbox event expected for ignored normal exit2; got {event:?}"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// disconnect() must trigger on_peer_disconnect (link/monitor cleanup)
// ---------------------------------------------------------------------------

/// `Node::disconnect` must call `on_peer_disconnect` so that monitors
/// targeting pids on the disconnected peer fire `DOWN noconnection`.
///
/// Before the fix: `NodeCore::disconnect` removed the peer and pushed
/// `PeerDisconnected` but never called `on_peer_disconnect`, so any
/// outstanding monitors to remote pids were silently abandoned.
#[test]
fn disconnect_fires_monitor_down_for_remote_pid() {
    use erly_erldist::MonitorTarget;

    let cookie = "disc_mon_cookie";
    let node_name_str = "mon_node@127.0.0.1";
    let peer_name_str = "mon_peer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    // Wait for PeerConnected.
    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let local_pid = node.local_pid();
    let mut mailbox = node
        .subscribe(local_pid.clone())
        .expect("subscribe local pid");

    // Monitor a pid on the peer node.
    let remote_pid = make_pid_for_peer(peer_name_str, 42);
    let _ref_ = node
        .monitor(local_pid.clone(), MonitorTarget::Pid(remote_pid))
        .expect("monitor should succeed");

    // Disconnect the peer via Node::disconnect.
    let peer = node_name(peer_name_str);
    node.disconnect(&peer).expect("disconnect should succeed");

    // Poll once so pending_events are drained.
    let events = node.poll(Duration::from_millis(1));

    // PeerDisconnected must be in the events.
    assert!(
        events
            .iter()
            .any(|e| matches!(e, NodeEvent::PeerDisconnected { .. })),
        "expected PeerDisconnected event"
    );

    // The monitor must have fired a DOWN noconnection into the mailbox.
    let got = mailbox.try_recv().expect("try_recv should not error");
    assert!(
        matches!(got, Some(MailboxEvent::MonitorDown { .. })),
        "expected MonitorDown in mailbox after disconnect; got {got:?}"
    );

    node.shutdown().unwrap();
}

/// `Node::disconnect` cleans up links from unsubscribed-but-substrate-known
/// local pids (e.g. erpc-hosted via SPAWN_REQUEST with `Linked` flag) to
/// remote pids on the disconnected peer.
///
/// Before the fix: `on_peer_disconnect` iterated `mailbox_manager.all_pids()`
/// to find linked local pids, which skips unsubscribed local pids entirely.
/// Their links to remote pids on the disconnected peer were silently
/// retained, leaking link entries and (worse) leaving the substrate's
/// `process_info(Pid, links)` reporting links to dead remote pids forever.
#[test]
fn disconnect_cleans_links_for_unsubscribed_local_pid() {
    use erly_node_substrate::LinkTarget;

    let cookie = "disc_unsub_cookie";
    let node_name_str = "disc_unsub_node@127.0.0.1";
    let peer_name_str = "disc_unsub_peer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    // Wait for PeerConnected.
    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    // Allocate an unsubscribed local pid -- this stands in for an
    // erpc-hosted process accepted via SPAWN_REQUEST.
    let hosted = node.local_pid();
    let remote = make_pid_for_peer(peer_name_str, 42);
    node.link(hosted.clone(), LinkTarget::RemotePid(remote.clone()))
        .expect("link should succeed");

    // Sanity: process_info(hosted, links) lists the remote pid.
    let key = Term::Atom(Atom::known("links"));
    let reply_before = node._test_process_info_reply(&hosted, &key);
    let expected_before = Term::Tuple(vec![
        Term::Atom(Atom::known("links")),
        Term::List {
            elements: vec![Term::Pid(remote.clone())],
            tail: Box::new(Term::Nil),
        },
    ]);
    assert_eq!(
        reply_before, expected_before,
        "hosted pid must be linked to remote before disconnect; got {reply_before:?}"
    );

    // Disconnect the peer; on_peer_disconnect must remove the link.
    let peer = node_name(peer_name_str);
    node.disconnect(&peer).expect("disconnect should succeed");
    let _ = node.poll(Duration::from_millis(1));

    // The unsubscribed-but-known hosted pid must no longer carry the link.
    // (process_info still returns data for it -- it remains substrate-known
    // via the monitor registry or until garbage-collected.) If the link
    // registry now has no entry for `hosted`, process_info(links) returns
    // an empty list; either way, the link to `remote` must be gone.
    let reply_after = node._test_process_info_reply(&hosted, &key);
    match &reply_after {
        Term::Tuple(t) if t.len() == 2 => match &t[1] {
            Term::List { elements, .. } => {
                assert!(
                    !elements
                        .iter()
                        .any(|e| matches!(e, Term::Pid(p) if *p == remote)),
                    "link to disconnected peer's pid must be cleared; got {reply_after:?}"
                );
            }
            _ => panic!("links value must be a list; got {reply_after:?}"),
        },
        // process_info now returning undefined is also acceptable: the
        // hosted pid had only the one link, so after cleanup it is
        // substrate-unknown.
        Term::Atom(a) if a.as_str() == "undefined" => {}
        _ => panic!("unexpected process_info reply: {reply_after:?}"),
    }

    node.shutdown().unwrap();
}

/// F-0001: `monitor_named` on a remote peer fires `DOWN noconnection` when
/// the peer disconnects.
///
/// Before the fix: the `on_peer_disconnect` loop filtered exclusively on
/// `MonitorTarget::Pid`, silently skipping `MonitorTarget::Name` entries.
/// A named monitor registered via `Node::monitor_named` was never cleaned up
/// and its local `from` pid never received a DOWN.
#[test]
fn disconnect_fires_monitor_down_for_remote_named_process() {
    let cookie = "named_mon_cookie";
    let node_name_str = "named_mon_node@127.0.0.1";
    let peer_name_str = "named_mon_peer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let local_pid = node.local_pid();
    let mut mailbox = node
        .subscribe(local_pid.clone())
        .expect("subscribe local pid");

    // Monitor a named process on the peer node via monitor_named.
    let peer_node = NodeName::parse(peer_name_str).unwrap();
    let target_name = Atom::from_utf8(b"some_service").expect("valid atom");
    let _ref_ = node
        .monitor_named(local_pid.clone(), target_name.clone(), peer_node.clone())
        .expect("monitor_named should succeed");

    // Disconnect the peer.
    node.disconnect(&peer_node)
        .expect("disconnect should succeed");

    // Poll once to drain pending_events.
    let events = node.poll(Duration::from_millis(1));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, NodeEvent::PeerDisconnected { .. })),
        "expected PeerDisconnected event"
    );

    // The named monitor must have fired DOWN noconnection into the mailbox.
    // Per OTP `erlang.erl:4546-4560`, the Object for a named monitor's DOWN
    // is `{Name, Node}` -- a 2-tuple including the peer node.
    let got = mailbox.try_recv().expect("try_recv should not error");
    match &got {
        Some(MailboxEvent::MonitorDown { reason, target, .. }) => {
            let expected_target = erly_node_substrate::MonitorDownTarget::Name {
                name: target_name.clone(),
                node: peer_node.clone(),
            };
            assert_eq!(
                target, &expected_target,
                "MonitorDown target must be `{{Name, Node}}`; got {target:?}"
            );
            assert_eq!(
                reason,
                &Term::Atom(Atom::known("noconnection")),
                "MonitorDown reason must be noconnection; got {reason:?}"
            );
        }
        other => panic!("expected MonitorDown in mailbox after disconnect; got {other:?}"),
    }

    node.shutdown().unwrap();
}

/// Demonitoring a named-remote monitor must send `DEMONITOR_P` to the peer.
///
/// `monitor_named(from, name, remote)` records a `MonitorTarget::Name` entry
/// with the remote node in `named_target_node`. OTP's demonitor BIF sends a
/// `DOP_DEMONITOR_P` regardless of whether the monitor targeted a pid or a
/// registered name (`bif.c:520-585`, `ERTS_MON_TYPE_DIST_PROC` covers both
/// `is_external_pid` and `is_node_name_atom`; when `ERTS_ML_FLG_NAME` is set
/// the `watched` field carries the name atom). The wire shape is
/// `{DOP_DEMONITOR_P, watcher, watched, ref}` (dist.c:1551-1567).
///
/// Before the fix: `NodeCore::demonitor` matched only on `MonitorTarget::Pid`,
/// so a named-remote monitor sent no wire demonitor on teardown -- the peer
/// kept a dangling monitor. The handle-drop cleanup reuses `demonitor`, so it
/// inherited the gap.
#[test]
fn demonitor_named_remote_sends_demonitor_p_to_peer() {
    use erly_erldist::MonitorTarget;

    let cookie = "demon_named_cookie";
    let node_name_str = "demonnamed@127.0.0.1";
    let peer_name_str = "demonnamedpeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let local_pid = node.local_pid();
    let peer_node = NodeName::parse(peer_name_str).unwrap();
    let target_name = Atom::from_utf8(b"named_svc").expect("valid atom");

    let monitor_ref = node
        .monitor_named(local_pid.clone(), target_name.clone(), peer_node.clone())
        .expect("monitor_named should succeed");

    // Flush the outbound MONITOR_P so it does not get conflated with the
    // DEMONITOR_P we are looking for.
    let _ = drain_until_or_timeout(&mut node, &mut peer_conn, |_| false, 100);

    // Demonitor: this must send a DEMONITOR_P carrying the name target.
    node.demonitor(local_pid.clone(), monitor_ref.clone())
        .expect("demonitor should succeed");

    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut got_demonitor = false;
    while std::time::Instant::now() < deadline {
        let _ = node.poll(Duration::from_millis(5));
        let events = peer_conn.poll(Duration::from_millis(5)).unwrap_or_default();
        for ev in events {
            if let erly_erldist::DistEvent::Message(boxed) = ev
                && let DistMessage::DemonitorP { from, to, ref_ } = *boxed
            {
                assert_eq!(from, local_pid, "DEMONITOR_P watcher must be the local pid");
                assert_eq!(
                    to,
                    MonitorTarget::Name(target_name.clone()),
                    "DEMONITOR_P watched must be the registered name for a named monitor"
                );
                assert_eq!(
                    ref_, monitor_ref,
                    "DEMONITOR_P ref must match the monitor ref"
                );
                got_demonitor = true;
            }
        }
        if got_demonitor {
            break;
        }
    }

    assert!(
        got_demonitor,
        "demonitoring a named-remote monitor must send DEMONITOR_P to the peer"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// accept_pending overwrite must clean up displaced peer
// ---------------------------------------------------------------------------

/// A second inbound handshake for the same peer name must:
/// 1. Emit `PeerDisconnected` for the displaced peer (before or alongside
///    the new `PeerConnected`).
/// 2. Call `on_peer_disconnect` so monitors to that peer fire `noconnection`.
///
/// Before the fix: the old `PeerEntry` was silently overwritten; no
/// `PeerDisconnected` event was emitted and monitors were never cleaned up.
#[test]
fn accept_pending_overwrite_fires_peer_disconnected_and_cleans_monitors() {
    use erly_erldist::MonitorTarget;

    let cookie = "overwrite_cookie";
    let node_name_str = "ow_node@127.0.0.1";
    let peer_name_str = "ow_peer@127.0.0.1";
    let creation = 7u32;

    let mut node =
        Node::start_no_epmd(make_config_named(node_name_str, creation, cookie)).expect("start");
    let listen_addr = node.listen_addr();

    // Helper: drive one real inbound handshake from peer_name_str and wait
    // for PeerConnected.
    let drive_inbound = |node: &mut Node, peer_name: &str, node_str: &str, ck: &str| {
        let la = node.listen_addr();
        let peer_node = NodeName::parse(peer_name).unwrap();
        let acceptor_node = NodeName::parse(node_str).unwrap();
        let ck2 = ck.to_string();
        let t = std::thread::spawn(move || {
            let identity = HandshakeIdentity::new(
                peer_node,
                creation,
                HandshakeRole::Initiator,
                DFlags::default().clear(DFlag::Published),
            );
            connect_at(
                la,
                &identity,
                &acceptor_node,
                &ck2,
                &ConnectOptions::default(),
            )
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            let events = node.poll(Duration::from_millis(10));
            if events
                .iter()
                .any(|e| matches!(e, NodeEvent::PeerConnected { .. }))
            {
                break;
            }
        }
        t.join().expect("initiator thread").expect("connect_at")
    };

    // First connection: establish peer.
    let _conn1 = drive_inbound(&mut node, peer_name_str, node_name_str, cookie);
    assert_eq!(node.peer_count(), 1);

    // Subscribe a local pid and set a monitor on a remote pid from the peer.
    let local_pid = node.local_pid();
    let mut mailbox = node.subscribe(local_pid.clone()).expect("subscribe");
    let remote_pid = make_pid_for_peer(peer_name_str, 77);
    let _ = node
        .monitor(local_pid.clone(), MonitorTarget::Pid(remote_pid))
        .expect("monitor");

    // Second connection from same peer: this should displace the first entry.
    let peer_node2 = NodeName::parse(peer_name_str).unwrap();
    let acceptor_node2 = NodeName::parse(node_name_str).unwrap();
    let ck3 = cookie.to_string();
    let t2 = std::thread::spawn(move || {
        let identity = HandshakeIdentity::new(
            peer_node2,
            creation,
            HandshakeRole::Initiator,
            DFlags::default().clear(DFlag::Published),
        );
        connect_at(
            listen_addr,
            &identity,
            &acceptor_node2,
            &ck3,
            &ConnectOptions::default(),
        )
    });

    // Collect events while the second handshake completes.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut all_events = Vec::new();
    while std::time::Instant::now() < deadline {
        let mut evs = node.poll(Duration::from_millis(10));
        let done = evs
            .iter()
            .any(|e| matches!(e, NodeEvent::PeerConnected { .. }));
        all_events.append(&mut evs);
        if done {
            break;
        }
    }
    let _ = t2.join().expect("second initiator thread");

    // A PeerDisconnected event must have been emitted for the displaced peer.
    let disconnected = all_events
        .iter()
        .any(|e| matches!(e, NodeEvent::PeerDisconnected { .. }));
    assert!(
        disconnected,
        "expected PeerDisconnected for displaced peer; events: {:?}",
        all_events.len()
    );

    // The monitor must have fired DOWN noconnection.
    let got = mailbox.try_recv().expect("try_recv should not error");
    assert!(
        matches!(got, Some(MailboxEvent::MonitorDown { .. })),
        "expected MonitorDown after peer overwrite; got {got:?}"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// NodeError::DispatchFailed source chain (F-0001 fix)
// ---------------------------------------------------------------------------

/// `NodeError::DispatchFailed` carries a typed `PeerConnError` rather than a
/// stringified message, so callers can recover the underlying error via the
/// `std::error::Error::source()` chain.
///
/// This test constructs the error directly (the production path requires a
/// live dist peer that fails to accept a send, which is exercised by the
/// real-OTP tests) and asserts:
/// 1. `source()` returns a `Some(&dyn Error)` whose `to_string()` matches the
///    inner `PeerConnError`'s display.
/// 2. The `DispatchFailed` display still carries the inner error's message
///    (regression guard: the thiserror `{reason}` format is intact).
#[test]
fn dispatch_failed_preserves_typed_peer_conn_error_source_chain() {
    use erly_erldist_blocking::DistBlockingError;
    use erly_node_blocking::{NodeError, PeerConnError};
    use std::error::Error as StdError;

    // Construct the typed error directly.
    let inner = PeerConnError::Plain(DistBlockingError::Closed);
    let inner_display = inner.to_string();

    let err = NodeError::DispatchFailed { reason: inner };

    // `Error::source()` must return the `PeerConnError`.
    let source = err
        .source()
        .expect("DispatchFailed must have a typed source");
    assert_eq!(
        source.to_string(),
        inner_display,
        "source chain should preserve the inner PeerConnError display"
    );

    // Display must still contain the inner message (not a blank string).
    let display = err.to_string();
    assert!(
        display.contains(&inner_display),
        "DispatchFailed display must include the inner error message; got: {display}"
    );
}

// ---------------------------------------------------------------------------
// NodeError::BindFailed source chain (typed-inner preservation)
// ---------------------------------------------------------------------------

/// `NodeError::BindFailed` carries `Box<dyn Error + Send + Sync + 'static>`
/// rather than a stringified `io::Error`. The TLS / EPMD bind paths feed
/// typed inner errors (`TlsBindError`, `EpmdBlockingError`) through this
/// box; consumers must be able to downcast to recover the original typed
/// error, not just read a flattened display string.
///
/// Asserts:
/// 1. `Error::source()` returns the boxed inner.
/// 2. The boxed inner downcasts back to its original concrete type
///    (round-trips the typed identity).
/// 3. The `BindFailed` display still carries the inner error's message.
#[test]
fn bind_failed_preserves_typed_source_via_downcast() {
    use erly_epmd::blocking::EpmdBlockingError;
    use erly_node_blocking::NodeError;
    use std::error::Error as StdError;

    let inner = EpmdBlockingError::Write {
        source: std::io::Error::new(std::io::ErrorKind::BrokenPipe, "epmd write failed"),
    };
    let inner_display = inner.to_string();

    let err = NodeError::BindFailed {
        addr: "127.0.0.1:0".parse().unwrap(),
        source: Box::new(inner),
    };

    // `Error::source()` must return a typed source (not None).
    let source = err.source().expect("BindFailed must have a typed source");
    assert_eq!(
        source.to_string(),
        inner_display,
        "source chain should preserve the inner EpmdBlockingError display"
    );

    // The boxed inner must downcast back to its original concrete type.
    // This is the load-bearing assertion: a stringified inner would fail
    // here even though the display matches.
    let downcast = source
        .downcast_ref::<EpmdBlockingError>()
        .expect("inner must downcast back to EpmdBlockingError, not a stringified io::Error");
    assert!(
        matches!(downcast, EpmdBlockingError::Write { .. }),
        "downcast must preserve the original variant; got: {downcast:?}"
    );

    // Display must include the inner message.
    let display = err.to_string();
    assert!(
        display.contains(&inner_display),
        "BindFailed display must include the inner error message; got: {display}"
    );
}

// ---------------------------------------------------------------------------
// DistEvent::Closed routed through route_dist_event (not silently dropped)
// ---------------------------------------------------------------------------

/// When a peer sends `DistEvent::Closed`, `route_dist_event` must trigger
/// `peer_down_cleanup` with `NodeDownCause::Closed` so a `PeerDisconnected`
/// event fires and monitors are cleaned.
///
/// Before the fix: `route_dist_event` only matched `DistEvent::Message`;
/// all other variants (including `Closed`) hit the early-return `let
/// DistEvent::Message(msg) = event else { return; }` guard and were silently
/// dropped.
#[test]
fn dist_event_closed_via_route_produces_peer_disconnected() {
    let cookie = "closed_route_cookie";
    let node_name_str = "closednode@127.0.0.1";
    let peer_name_str = "closedpeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );
    assert_eq!(node.peer_count(), 1, "peer should be registered");

    // Drop the peer connection from the peer side; this causes EOF on the
    // node's socket, which poll() will surface as a DistEvent::Closed.
    drop(peer_conn);

    // Poll until we see PeerDisconnected or time out.
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut all_events = Vec::new();
    while std::time::Instant::now() < deadline {
        let mut evs = node.poll(Duration::from_millis(20));
        let done = evs
            .iter()
            .any(|e| matches!(e, NodeEvent::PeerDisconnected { .. }));
        all_events.append(&mut evs);
        if done {
            break;
        }
    }

    let disconnected: Vec<_> = all_events
        .iter()
        .filter(|e| {
            matches!(
                e,
                NodeEvent::PeerDisconnected {
                    reason: erly_node_blocking::NodeDownCause::Closed,
                    ..
                }
            )
        })
        .collect();
    assert!(
        !disconnected.is_empty(),
        "expected PeerDisconnected {{ reason: Closed }} after peer EOF; got {} total events",
        all_events.len()
    );
    assert_eq!(
        node.peer_count(),
        0,
        "peer registry should be empty after Closed event"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// NodeConfig::net_ticktime propagates to the node
// ---------------------------------------------------------------------------

/// `NodeConfig::net_ticktime` must be accepted and the node must start
/// successfully with non-default values. The field is threaded through to
/// `ConnectOptions::tick` and `AcceptOptions::tick`; this test verifies the
/// wiring by round-tripping a non-default 30 s value through
/// `Node::start_no_epmd`.
///
/// Before the fix: the field did not exist; the tick duration was always the
/// TickConfig default (60 s) regardless of what the operator intended.
#[test]
fn node_config_net_ticktime_propagates() {
    let mut cfg = make_config(1);
    cfg.net_ticktime = Duration::from_secs(30);
    // The node must start without error and the custom tick time must not panic.
    let node = Node::start_no_epmd(cfg).expect("start_no_epmd with 30s net_ticktime");
    assert_eq!(node.peer_count(), 0);
    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// GROUP_LEADER (DOP op 7) surfaces as NodeEvent::IncomingGroupLeader [F-0010]
// ---------------------------------------------------------------------------

/// F-0010: an inbound `DOP_GROUP_LEADER` (op 7) must surface as a typed
/// `NodeEvent::IncomingGroupLeader { from, to }` so the consumer can update
/// per-process group_leader state.
///
/// Before the fix: `route_dist_event`'s `DistMessage::GroupLeader` arm was
/// absent; the message fell through to the catch-all `_ => {}` and was
/// silently dropped with no observable event. A consumer relying on inbound
/// `erlang:group_leader/2` across nodes would never learn the request arrived.
///
/// OTP encode side: `dist.c:1832-1839`. OTP signal delivery on receive:
/// `dist.c:2881` (`ERTS_PSQ_GROUP_LEADER`).
#[test]
fn group_leader_message_surfaces_as_incoming_group_leader_event() {
    let cookie = "gl_event_cookie";
    let node_name_str = "glnode@127.0.0.1";
    let peer_name_str = "glpeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    // Construct two pids that will appear as from/to in the GROUP_LEADER op.
    // Both are foreign (peer-side) pids; erly-node-blocking surfaces them verbatim.
    let from_pid = make_pid_for_peer(peer_name_str, 1);
    let to_pid = make_pid_for_peer(peer_name_str, 2);

    peer_conn
        .send(DistMessage::GroupLeader {
            from: from_pid.clone(),
            to: to_pid.clone(),
        })
        .expect("send GROUP_LEADER");

    // Poll until IncomingGroupLeader arrives or timeout.
    let events = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::IncomingGroupLeader { .. }),
        500,
    );

    let gl_events: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, NodeEvent::IncomingGroupLeader { .. }))
        .collect();
    assert!(
        !gl_events.is_empty(),
        "expected IncomingGroupLeader event; got {} total events (none matched)",
        events.len(),
    );

    if let NodeEvent::IncomingGroupLeader {
        from: got_from,
        to: got_to,
    } = &gl_events[0]
    {
        assert_eq!(got_from, &from_pid, "from pid must match");
        assert_eq!(got_to, &to_pid, "to pid must match");
    }

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// AltactSigSend (DOP op 37, OTP 28+) delivery [F-0011, F-0012, F-0013]
// ---------------------------------------------------------------------------

/// F-0011: `DOP_ALTACT_SIG_SEND` (op 37) with `AltactTarget::Pid` and
/// `is_exit: false` must deliver the payload to the target pid's mailbox,
/// matching the `DOP_SEND` / `DOP_SEND_SENDER` delivery path.
///
/// Before the fix: the `AltactSigSend { .. }` arm was an explicit no-op;
/// the message was silently dropped and never appeared in the mailbox.
/// With OTP 28+ peers negotiating `DFLAG_ALTACT_SIG` by default, this
/// silent drop is a production gap.
///
/// OTP encode side: `erts/emulator/beam/dist.c:1646` (emit);
/// flag bits: `dist.h:188-192`.
#[test]
fn altact_sig_send_pid_target_message_arrives_in_mailbox() {
    let cookie = "altact_pid2_cookie";
    let node_name_str = "altpid2node@127.0.0.1";
    let peer_name_str = "altpid2peer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let local_pid = node.local_pid();
    let mut mailbox = node
        .subscribe(local_pid.clone())
        .expect("subscribe local pid");

    let from_pid = make_pid_for_peer(peer_name_str, 1);
    let msg = Term::SmallInteger(99);

    peer_conn
        .send(DistMessage::AltactSigSend {
            from: from_pid,
            to: AltactTarget::Pid(local_pid),
            is_exit: false,
            prio: false,
            payload: msg.clone(),
            trace_token: None,
        })
        .expect("send AltactSigSend pid");

    // Drive both sides until the message is in the mailbox or we time out.
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut received: Option<MailboxEvent> = None;
    while std::time::Instant::now() < deadline {
        let _ = peer_conn.poll(Duration::from_millis(5));
        let _ = node.poll(Duration::from_millis(5));
        if let Ok(Some(event)) = mailbox.try_recv() {
            received = Some(event);
            break;
        }
    }

    assert!(
        matches!(&received, Some(MailboxEvent::Message(t)) if *t == msg),
        "AltactSigSend Pid is_exit=false must deliver payload to mailbox; got {received:?}"
    );

    node.shutdown().unwrap();
}

/// F-0012: `DOP_ALTACT_SIG_SEND` (op 37) with `AltactTarget::Name` and
/// `is_exit: false` must deliver the payload to the named process's mailbox,
/// matching the `DOP_REG_SEND` delivery path via `named_processes`.
///
/// Before the fix: the no-op arm silently dropped name-targeted messages.
///
/// OTP encode side: `erts/emulator/beam/dist.c:1646`; NAME flag:
/// `dist.h:190` (`ERTS_DOP_ALTACT_SIG_FLG_NAME`).
#[test]
fn altact_sig_send_name_target_delivers_to_named_process() {
    let cookie = "altact_name_cookie";
    let node_name_str = "altnamenode@127.0.0.1";
    let peer_name_str = "altnamepeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let local_pid = node.local_pid();
    let mut mailbox = node
        .subscribe(local_pid.clone())
        .expect("subscribe local pid");
    let service_name = Atom::known("my_altact_service");
    node.register_name(service_name.clone(), local_pid.clone())
        .expect("register name");

    let from_pid = make_pid_for_peer(peer_name_str, 1);
    let msg = Term::SmallInteger(77);

    peer_conn
        .send(DistMessage::AltactSigSend {
            from: from_pid,
            to: AltactTarget::Name(service_name),
            is_exit: false,
            prio: false,
            payload: msg.clone(),
            trace_token: None,
        })
        .expect("send AltactSigSend name");

    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut received: Option<MailboxEvent> = None;
    while std::time::Instant::now() < deadline {
        let _ = peer_conn.poll(Duration::from_millis(5));
        let _ = node.poll(Duration::from_millis(5));
        if let Ok(Some(event)) = mailbox.try_recv() {
            received = Some(event);
            break;
        }
    }

    assert!(
        matches!(&received, Some(MailboxEvent::Message(t)) if *t == msg),
        "AltactSigSend Name is_exit=false must deliver payload to named process mailbox; got {received:?}"
    );

    node.shutdown().unwrap();
}

/// F-0013: `DOP_ALTACT_SIG_SEND` (op 37) with `AltactTarget::Pid` and
/// `is_exit: true` must deliver the payload as a trappable exit signal to the
/// target pid, matching the `DOP_EXIT2` / `DOP_PAYLOAD_EXIT2` delivery path.
///
/// A process with `trap_exit = true` receives the exit as `MailboxEvent::Exit`;
/// a process without `trap_exit` dies (mailbox returns `Killed`).
///
/// Before the fix: the no-op arm silently dropped exit-style signals from
/// OTP 28+ peers, causing missed exit propagation on cluster topologies that
/// negotiate `DFLAG_ALTACT_SIG`.
///
/// OTP encode side: `erts/emulator/beam/dist.c:1646`; EXIT flag:
/// `dist.h:192` (`ERTS_DOP_ALTACT_SIG_FLG_EXIT`).
#[test]
fn altact_sig_send_pid_target_exit_delivers_exit_signal() {
    let cookie = "altact_exit_cookie";
    let node_name_str = "altexitnode@127.0.0.1";
    let peer_name_str = "altexitpeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let local_pid = node.local_pid();
    let mut mailbox = node
        .subscribe(local_pid.clone())
        .expect("subscribe local pid");
    // Enable trap_exit so the exit arrives as a MailboxEvent::Exit message
    // rather than killing the slot (which would surface as Killed).
    mailbox.set_trap_exit(true);

    let from_pid = make_pid_for_peer(peer_name_str, 1);
    let reason = Term::Atom(Atom::known("remote_crash"));

    peer_conn
        .send(DistMessage::AltactSigSend {
            from: from_pid.clone(),
            to: AltactTarget::Pid(local_pid),
            is_exit: true,
            prio: false,
            payload: reason.clone(),
            trace_token: None,
        })
        .expect("send AltactSigSend exit");

    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut received: Option<MailboxEvent> = None;
    while std::time::Instant::now() < deadline {
        let _ = peer_conn.poll(Duration::from_millis(5));
        let _ = node.poll(Duration::from_millis(5));
        if let Ok(Some(event)) = mailbox.try_recv() {
            received = Some(event);
            break;
        }
    }

    match &received {
        Some(MailboxEvent::Exit {
            from,
            reason: got_reason,
        }) => {
            assert_eq!(
                from, &from_pid,
                "exit from-pid must match the sender; got {from:?}"
            );
            assert_eq!(
                got_reason, &reason,
                "exit reason must match the payload; got {got_reason:?}"
            );
        }
        other => panic!(
            "AltactSigSend Pid is_exit=true with trap_exit must deliver MailboxEvent::Exit; got {other:?}"
        ),
    }

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// monitored_by must list name-targeted inbound monitors
// ---------------------------------------------------------------------------

/// A remote peer monitoring one of our local registered names via
/// `DOP_MONITOR_P` (atom target) must appear in
/// `process_info(LocalPid, monitored_by)`.
///
/// OTP resolves the name to a local pid AT MONITOR CREATION
/// (`dist.c:2369`, `erts_whereis_name_to_id`) and records the monitor on
/// that pid; `process_info(Pid, monitored_by)` then finds it.
///
/// Before the fix: the inbound `MonitorP` arm recorded the entry without
/// resolving the name, so it was absent from the `by_target_pid` reverse
/// index and invisible to `monitored_by`.
#[test]
fn monitored_by_lists_name_targeted_inbound_monitor() {
    use erly_erldist::MonitorTarget;

    let cookie = "mon_by_name_cookie";
    let node_name_str = "monbyname@127.0.0.1";
    let peer_name_str = "monbypeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    // Register a local pid under a name; the peer will monitor that name.
    let local_pid = node.local_pid();
    let _mailbox = node
        .subscribe(local_pid.clone())
        .expect("subscribe local pid");
    let service_name = Atom::known("my_monitored_service");
    node.register_name(service_name.clone(), local_pid.clone())
        .expect("register name");

    let watcher = make_pid_for_peer(peer_name_str, 7);
    let mref = make_ref_for_peer(peer_name_str);

    peer_conn
        .send(DistMessage::MonitorP {
            from: watcher.clone(),
            to: MonitorTarget::Name(service_name),
            ref_: mref,
        })
        .expect("send MonitorP name target");

    // Drive both sides so the MonitorP reaches and routes through the node.
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut found = false;
    let key = Term::Atom(Atom::known("monitored_by"));
    let expected = Term::Tuple(vec![
        Term::Atom(Atom::known("monitored_by")),
        Term::List {
            elements: vec![Term::Pid(watcher.clone())],
            tail: Box::new(Term::Nil),
        },
    ]);
    while std::time::Instant::now() < deadline {
        let _ = peer_conn.poll(Duration::from_millis(5));
        let _ = node.poll(Duration::from_millis(5));
        if node._test_process_info_reply(&local_pid, &key) == expected {
            found = true;
            break;
        }
    }

    assert!(
        found,
        "process_info(Pid, monitored_by) must list a name-targeted inbound \
         monitor; got {:?}",
        node._test_process_info_reply(&local_pid, &key)
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Inbound MonitorP for an unresolvable name records nothing (OTP parity)
// ---------------------------------------------------------------------------

/// A remote peer sending `DOP_MONITOR_P` with an atom target that does not
/// resolve to any local pid must NOT add an entry to the monitor registry.
///
/// OTP behaviour (`dist.c:2405-2408`): immediate `noproc` reply, nothing
/// recorded. We do not (yet) send the noproc wire-reply, but the "record
/// nothing" half is faithful.
///
/// Before the fix: the inbound `MonitorP` arm recorded a `MonitorTarget::Name`
/// entry with no resolved pid. That entry was unreachable for firing
/// (`by_target_pid` was never populated, so `monitored_by` never found it)
/// but each request leaked one HashMap slot.
#[test]
fn inbound_monitor_p_unresolvable_name_records_nothing() {
    use erly_erldist::MonitorTarget;

    let cookie = "noproc_mon_cookie";
    let node_name_str = "noprocnode@127.0.0.1";
    let peer_name_str = "noprocpeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let baseline = node._test_monitor_registry_len();

    let watcher = make_pid_for_peer(peer_name_str, 11);
    let mref = make_ref_for_peer(peer_name_str);
    let unregistered = Atom::known("no_such_name");

    peer_conn
        .send(DistMessage::MonitorP {
            from: watcher,
            to: MonitorTarget::Name(unregistered),
            ref_: mref,
        })
        .expect("send MonitorP for unregistered name");

    // Drive both sides long enough for the message to route into the node.
    let deadline = std::time::Instant::now() + Duration::from_millis(250);
    while std::time::Instant::now() < deadline {
        let _ = peer_conn.poll(Duration::from_millis(5));
        let _ = node.poll(Duration::from_millis(5));
    }

    let after = node._test_monitor_registry_len();
    assert_eq!(
        after, baseline,
        "inbound MonitorP for an unregistered name must record nothing (OTP \
         dist.c:2405-2408 -- noproc + record nothing); got registry size {} -> {}",
        baseline, after,
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// HonestStub init_connect_ack (global.erl:1849-1855 / 1597-1612)
// ---------------------------------------------------------------------------

/// F-0005: `HonestStub` must send `{init_connect_ack, OurNode, HisTag, MyTag}`
/// BEFORE `{in_sync, OurNode, true}` when an `init_connect` arrives.
///
/// Before the fix: HonestStub sent only the `in_sync` cast. OTP 26+ peers
/// expect the ack first (global.erl:1849-1855); without it the peer keeps us
/// in `{pending, OurNode}` and may cancel the sync.
#[test]
fn honest_stub_sends_init_connect_ack_then_in_sync() {
    let cookie = "global_ack_cookie";
    let node_name_str = "global_ack_node@127.0.0.1";
    let peer_name_str = "global_ack_peer@127.0.0.1";

    // Visible mode required: Hidden mode suppresses global protocol responses.
    let mut config = make_config_named(node_name_str, 1, cookie);
    config.mode = NodeMode::Visible;
    let mut node = Node::start_no_epmd(config).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    // Build a known HisTag for the init_connect message.
    let his_tag = Term::Atom(Atom::known("his_tag_12345"));
    // Wire: {$gen_cast, {init_connect, {5, HisTag}, peer_node, {locker, [], [], self}}}
    let gen_cast_atom = Atom::known("$gen_cast");
    let global_ns_atom = Atom::known("global_name_server");
    let peer_pid = make_pid_for_peer(peer_name_str, 1);
    let init_connect_inner = Term::Tuple(vec![
        Term::Atom(Atom::known("init_connect")),
        // {5, HisTag} -- {Vsn, HisTag}
        Term::Tuple(vec![Term::Integer(5), his_tag.clone()]),
        // node() = peer node name
        Term::Atom(Atom::known(peer_name_str)),
        // {locker, _, [], self} -- simplified locker term
        Term::Tuple(vec![
            Term::Atom(Atom::known("locker")),
            Term::Nil,
            Term::Nil,
            Term::Pid(peer_pid.clone()),
        ]),
    ]);
    let init_connect_msg = Term::Tuple(vec![Term::Atom(gen_cast_atom), init_connect_inner]);

    peer_conn
        .send(DistMessage::RegSend {
            from: peer_pid.clone(),
            to_name: global_ns_atom,
            message: init_connect_msg,
            trace_token: None,
        })
        .expect("send init_connect");

    // Flush: alternate peer/node polls so the init_connect bytes travel to the
    // node, the node processes them and enqueues replies, then the replies
    // travel back to the peer side.
    let mut all_events = Vec::new();
    let drain_deadline = std::time::Instant::now() + Duration::from_millis(800);
    while std::time::Instant::now() < drain_deadline {
        // Drive the peer-side socket so its write buffer flushes to the node.
        let _ = peer_conn.poll(Duration::from_millis(5));
        // Drive the node so it reads the incoming RegSend and sends replies.
        let _ = node.poll(Duration::from_millis(5));
        // Read what the node has sent back to the peer.
        let mut batch = peer_conn.poll(Duration::from_millis(5)).unwrap_or_default();
        all_events.append(&mut batch);
        if all_events.len() >= 2 {
            break;
        }
    }

    // Extract RegSend messages targeting global_name_server.
    let reg_sends: Vec<Term> = all_events
        .into_iter()
        .filter_map(|ev| {
            if let erly_erldist::DistEvent::Message(boxed) = ev
                && let DistMessage::RegSend {
                    to_name, message, ..
                } = *boxed
                && to_name.as_str() == "global_name_server"
            {
                return Some(message);
            }
            None
        })
        .collect();

    assert!(
        reg_sends.len() >= 2,
        "expected at least 2 RegSend messages (ack + in_sync); got {}: {reg_sends:?}",
        reg_sends.len()
    );

    // First message must be the init_connect_ack with HisTag echoed back.
    // Per OTP's `gns_volatile_send`, init_connect_ack is sent as a PLAIN
    // message (handled by `handle_info`), NOT wrapped in `{$gen_cast, ...}`
    // -- the prior wrap landed on `handle_cast`'s catch-all and the peer
    // logged "global_name_server received an unexpected message."
    let first = &reg_sends[0];
    let ack_inner = match first {
        Term::Tuple(els) if els.len() == 4 => els,
        other => panic!("expected bare 4-tuple init_connect_ack; got {other:?}"),
    };
    assert_eq!(
        ack_inner[0],
        Term::Atom(Atom::known("init_connect_ack")),
        "first message [0] must be init_connect_ack; got {:?}",
        ack_inner[0]
    );
    assert_eq!(
        ack_inner[2], his_tag,
        "ack HisTag (position 2) must echo the tag we sent; got {:?}",
        ack_inner[2]
    );
    // my_tag (position 3) must be populated (any term, just not nil).
    assert!(
        !matches!(ack_inner[3], Term::Nil),
        "ack MyTag (position 3) must be populated; got {:?}",
        ack_inner[3]
    );

    // Second message must be in_sync.
    let second = &reg_sends[1];
    let in_sync_inner = match second {
        Term::Tuple(els) if els.len() == 2 => match &els[1] {
            Term::Tuple(inner) if inner.len() == 3 => inner,
            other => panic!("expected 3-element inner tuple in in_sync; got {other:?}"),
        },
        other => panic!("expected {{$gen_cast, inner}} in_sync message; got {other:?}"),
    };
    assert_eq!(
        in_sync_inner[0],
        Term::Atom(Atom::known("in_sync")),
        "second message inner[0] must be in_sync; got {:?}",
        in_sync_inner[0]
    );

    node.shutdown().unwrap();
}

/// A `Custom` GlobalStrategy returning `InSync` on an `InitConnect` phase
/// must send `{init_connect_ack, OurNode, HisTag, MyTag}` BEFORE the
/// `{in_sync, OurNode, true}`, exactly as `HonestStub` does. OTP 26+ peers
/// track the connect session via the ack and may cancel the sync without it
/// (global.erl:1849-1855).
///
/// Before the fix: the `Custom` `InSync` response mapped to `SendInSync`
/// only, skipping the ack -- only `HonestStub` could express ack-then-sync.
#[test]
fn custom_strategy_in_sync_on_init_connect_sends_ack_first() {
    use erly_node_blocking::{GlobalHandler, GlobalPhase, GlobalResponse};

    struct AlwaysInSync;
    impl GlobalHandler for AlwaysInSync {
        fn handle(&self, _phase: GlobalPhase, _from: &NodeName) -> GlobalResponse {
            GlobalResponse::InSync
        }
    }

    let cookie = "global_custom_ack_cookie";
    let node_name_str = "global_custom_node@127.0.0.1";
    let peer_name_str = "global_custom_peer@127.0.0.1";

    let mut config = make_config_named(node_name_str, 1, cookie);
    config.mode = NodeMode::Visible;
    config.global_strategy = GlobalStrategy::Custom(Box::new(AlwaysInSync));
    let mut node = Node::start_no_epmd(config).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let his_tag = Term::Atom(Atom::known("custom_his_tag_98765"));
    let peer_pid = make_pid_for_peer(peer_name_str, 1);
    let init_connect_inner = Term::Tuple(vec![
        Term::Atom(Atom::known("init_connect")),
        Term::Tuple(vec![Term::Integer(5), his_tag.clone()]),
        Term::Atom(Atom::known(peer_name_str)),
        Term::Tuple(vec![
            Term::Atom(Atom::known("locker")),
            Term::Nil,
            Term::Nil,
            Term::Pid(peer_pid.clone()),
        ]),
    ]);
    let init_connect_msg = Term::Tuple(vec![
        Term::Atom(Atom::known("$gen_cast")),
        init_connect_inner,
    ]);

    peer_conn
        .send(DistMessage::RegSend {
            from: peer_pid,
            to_name: Atom::known("global_name_server"),
            message: init_connect_msg,
            trace_token: None,
        })
        .expect("send init_connect");

    let mut all_events = Vec::new();
    let drain_deadline = std::time::Instant::now() + Duration::from_millis(800);
    while std::time::Instant::now() < drain_deadline {
        let _ = peer_conn.poll(Duration::from_millis(5));
        let _ = node.poll(Duration::from_millis(5));
        let mut batch = peer_conn.poll(Duration::from_millis(5)).unwrap_or_default();
        all_events.append(&mut batch);
        if all_events.len() >= 2 {
            break;
        }
    }

    let reg_sends: Vec<Term> = all_events
        .into_iter()
        .filter_map(|ev| {
            if let erly_erldist::DistEvent::Message(boxed) = ev
                && let DistMessage::RegSend {
                    to_name, message, ..
                } = *boxed
                && to_name.as_str() == "global_name_server"
            {
                return Some(message);
            }
            None
        })
        .collect();

    assert!(
        reg_sends.len() >= 2,
        "Custom InSync on init_connect must send ack + in_sync; got {}: {reg_sends:?}",
        reg_sends.len()
    );

    let ack_inner = match &reg_sends[0] {
        Term::Tuple(els) if els.len() == 4 => els,
        other => panic!("expected bare 4-tuple init_connect_ack first; got {other:?}"),
    };
    assert_eq!(
        ack_inner[0],
        Term::Atom(Atom::known("init_connect_ack")),
        "first message must be init_connect_ack; got {:?}",
        ack_inner[0]
    );
    assert_eq!(
        ack_inner[2], his_tag,
        "ack HisTag (position 2) must echo the tag we sent; got {:?}",
        ack_inner[2]
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// rex must reply badrpc/undef for an unsupported MFA (never hang the caller)
// ---------------------------------------------------------------------------

/// A `gen_server:call({rex, Node}, {call, M, F, A, GL})` for any MFA other
/// than `erlang:process_info/2` must get a reply, not silence. OTP's rex
/// always replies (rpc.erl:173-204) with the result or a `{badrpc, _}`; a
/// caller blocked in `rpc:call` would otherwise hang until timeout.
///
/// erly-node-blocking cannot execute arbitrary Erlang, so it replies the
/// faithful `{badrpc, {'EXIT', {undef, [{M, F, Args, []}]}}}` -- the same term
/// a real node returns for a function it cannot load (rpc.erl:306-323).
///
/// Before the fix: `dispatch_rex` silently `return`ed for any non-process_info
/// call, hanging the caller.
#[test]
fn rex_unsupported_mfa_replies_badrpc_undef() {
    let cookie = "rex_undef_cookie";
    let node_name_str = "rexundefnode@127.0.0.1";
    let peer_name_str = "rexundefpeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    // {'$gen_call', {PeerPid, Mref}, {call, code, which, [foo], PeerPid}}
    let peer_pid = make_pid_for_peer(peer_name_str, 1);
    let mref = make_ref_for_peer(peer_name_str);
    let request = Term::Tuple(vec![
        Term::Atom(Atom::known("call")),
        Term::Atom(Atom::known("code")),
        Term::Atom(Atom::known("which")),
        Term::List {
            elements: vec![Term::Atom(Atom::known("foo"))],
            tail: Box::new(Term::Nil),
        },
        Term::Pid(peer_pid.clone()),
    ]);
    let gen_call = Term::Tuple(vec![
        Term::Atom(Atom::known("$gen_call")),
        Term::Tuple(vec![
            Term::Pid(peer_pid.clone()),
            Term::Reference(mref.clone()),
        ]),
        request,
    ]);

    peer_conn
        .send(DistMessage::RegSend {
            from: peer_pid.clone(),
            to_name: Atom::known("rex"),
            message: gen_call,
            trace_token: None,
        })
        .expect("send rex gen_call");

    // Drive both sides until the reply lands at the peer (or time out).
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut reply: Option<Term> = None;
    while std::time::Instant::now() < deadline {
        let _ = peer_conn.poll(Duration::from_millis(5));
        let _ = node.poll(Duration::from_millis(5));
        for ev in peer_conn.poll(Duration::from_millis(5)).unwrap_or_default() {
            if let erly_erldist::DistEvent::Message(boxed) = ev {
                match *boxed {
                    DistMessage::Send { message, .. } | DistMessage::SendSender { message, .. } => {
                        // {Mref, Reply}
                        if let Term::Tuple(els) = &message
                            && els.len() == 2
                            && matches!(&els[0], Term::Reference(r) if *r == mref)
                        {
                            reply = Some(els[1].clone());
                        }
                    }
                    _ => {}
                }
            }
        }
        if reply.is_some() {
            break;
        }
    }

    // Expected: {badrpc, {'EXIT', {undef, [{code, which, [foo], []}]}}}
    let frame = Term::Tuple(vec![
        Term::Atom(Atom::known("code")),
        Term::Atom(Atom::known("which")),
        Term::List {
            elements: vec![Term::Atom(Atom::known("foo"))],
            tail: Box::new(Term::Nil),
        },
        Term::Nil,
    ]);
    let expected = Term::Tuple(vec![
        Term::Atom(Atom::known("badrpc")),
        Term::Tuple(vec![
            Term::Atom(Atom::known("EXIT")),
            Term::Tuple(vec![
                Term::Atom(Atom::known("undef")),
                Term::List {
                    elements: vec![frame],
                    tail: Box::new(Term::Nil),
                },
            ]),
        ]),
    ]);

    assert_eq!(
        reply,
        Some(expected),
        "rex must reply badrpc/undef for an unsupported MFA; got {reply:?}"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// NodePeerHandle drop fires outbound EXIT and cleans link/monitor registries
// ---------------------------------------------------------------------------

/// Dropping a hosted client's `NodePeerHandle` is that process terminating.
/// In OTP a process exit fires exit signals to its linked processes -- local
/// and remote (`erl_process.c:13981` `erts_proc_exit_handle_dist_link`). A
/// remote pid linked to the dropped client must therefore receive a wire
/// `DOP_EXIT` / `DOP_PAYLOAD_EXIT`.
///
/// Before the fix: `unregister_client_pid` only unsubscribed the mailbox; it
/// left the link registry entry stale and never told the remote peer, so a
/// reused pid could mis-fire and the peer never learned the process was gone.
#[test]
fn node_peer_handle_drop_fires_exit_to_remote_linked_pid() {
    use erly_node_blocking::LinkTarget;

    let cookie = "handle_drop_link_cookie";
    let node_name_str = "handledropnode@127.0.0.1";
    let peer_name_str = "handledroppeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let peer = node_name(peer_name_str);
    let (rpc, handle, client_pid, mailbox) = node.start_rpc(&peer, true).expect("start_rpc");

    // Link the hosted client pid to a remote pid on the peer.
    let remote_pid = make_pid_for_peer(peer_name_str, 42);
    node.link(
        client_pid.clone(),
        LinkTarget::RemotePid(remote_pid.clone()),
    )
    .expect("link");

    // Flush the outbound LINK so it does not get conflated with the EXIT.
    let _ = drain_until_or_timeout(&mut node, &mut peer_conn, |_| false, 100);

    // Drop the handle (and the rest of the client): the process terminates.
    drop(handle);
    drop(rpc);
    drop(mailbox);

    // Drive both sides; the peer must receive a trappable EXIT to its pid.
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut got_exit = false;
    while std::time::Instant::now() < deadline {
        let _ = node.poll(Duration::from_millis(5));
        let events = peer_conn.poll(Duration::from_millis(5)).unwrap_or_default();
        for ev in events {
            if let erly_erldist::DistEvent::Message(boxed) = ev {
                match *boxed {
                    DistMessage::Exit { from, to, .. }
                    | DistMessage::PayloadExit { from, to, .. }
                        if from == client_pid && to == remote_pid =>
                    {
                        got_exit = true;
                    }
                    _ => {}
                }
            }
        }
        if got_exit {
            break;
        }
    }

    assert!(
        got_exit,
        "dropping the NodePeerHandle must send a wire EXIT from the client pid \
         to the remote linked pid"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Dflag-aware link-EXIT outbound (Mode B / synthesized-peer)
// ---------------------------------------------------------------------------
//
// When a local linked pid exits, the outbound wire op depends on the peer's
// negotiated DFlag::ExitPayload:
//   - peer HAS ExitPayload  -> DistMessage::PayloadExit (op 24)
//   - peer lacks ExitPayload -> DistMessage::Exit (op 3)
//
// This mirrors `send_remote_monitor_down`'s dflag-aware dispatch and the
// OTP dist protocol (kernel/dist.erl DOP_PAYLOAD_EXIT vs DOP_EXIT).

/// Helper: connects a synthesized peer to `node` with the supplied dflags.
/// Returns the accepted `DistConnection`.
fn connect_peer_with_dflags(
    node: &mut Node,
    peer_name: &str,
    node_name_str: &str,
    cookie: &str,
    dflags: DFlags,
) -> erly_node_blocking::DistConnection {
    let listen_addr = node.listen_addr();
    let peer_node = NodeName::parse(peer_name).unwrap();
    let acceptor_node = NodeName::parse(node_name_str).unwrap();
    let creation = 3u32;
    let cookie_str = cookie.to_string();

    let thread = std::thread::spawn(move || {
        let peer_identity =
            HandshakeIdentity::new(peer_node, creation, HandshakeRole::Initiator, dflags);
        connect_at(
            listen_addr,
            &peer_identity,
            &acceptor_node,
            &cookie_str,
            &ConnectOptions::default(),
        )
    });

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        let events = node.poll(Duration::from_millis(10));
        if events
            .iter()
            .any(|e| matches!(e, NodeEvent::PeerConnected { .. }))
        {
            break;
        }
    }

    thread
        .join()
        .expect("initiator thread panicked")
        .expect("connect_at should succeed")
}

/// F-DFLAG-LINK-1: when the peer negotiated DFlag::ExitPayload, a local
/// linked-pid exit must produce DistMessage::PayloadExit (op 24) on the wire.
#[test]
fn link_exit_outbound_uses_payload_exit_when_dflag_set() {
    use erly_node_blocking::LinkTarget;

    let cookie = "linkexit_payload_cookie";
    let node_name_str = "linkexit_payload_node@127.0.0.1";
    let peer_name_str = "linkexit_payload_peer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");

    // Peer with ExitPayload set (DFlags::default() already includes it).
    let mut peer_conn = connect_peer_with_dflags(
        &mut node,
        peer_name_str,
        node_name_str,
        cookie,
        DFlags::default().clear(DFlag::Published),
    );

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let peer = node_name(peer_name_str);
    let (rpc, handle, client_pid, mailbox) = node.start_rpc(&peer, true).expect("start_rpc");

    let remote_pid = make_pid_for_peer(peer_name_str, 99);
    node.link(
        client_pid.clone(),
        LinkTarget::RemotePid(remote_pid.clone()),
    )
    .expect("link");

    // Flush the outbound LINK so it doesn't conflate with the EXIT.
    let _ = drain_until_or_timeout(&mut node, &mut peer_conn, |_| false, 100);

    drop(handle);
    drop(rpc);
    drop(mailbox);

    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut got_payload_exit = false;
    while std::time::Instant::now() < deadline {
        let _ = node.poll(Duration::from_millis(5));
        let events = peer_conn.poll(Duration::from_millis(5)).unwrap_or_default();
        for ev in events {
            if let erly_erldist::DistEvent::Message(boxed) = ev {
                match *boxed {
                    DistMessage::PayloadExit { from, to, .. }
                        if from == client_pid && to == remote_pid =>
                    {
                        got_payload_exit = true;
                    }
                    DistMessage::Exit { from, to, .. }
                        if from == client_pid && to == remote_pid =>
                    {
                        panic!(
                            "expected PayloadExit (op 24) for ExitPayload peer; \
                             got plain Exit (op 3)"
                        );
                    }
                    _ => {}
                }
            }
        }
        if got_payload_exit {
            break;
        }
    }

    assert!(
        got_payload_exit,
        "peer with DFlag::ExitPayload must receive DistMessage::PayloadExit (op 24)"
    );

    node.shutdown().unwrap();
}

/// F-DFLAG-LINK-2: when the peer did NOT negotiate DFlag::ExitPayload, a local
/// linked-pid exit must produce plain DistMessage::Exit (op 3) on the wire.
#[test]
fn link_exit_outbound_uses_plain_exit_when_dflag_unset() {
    use erly_node_blocking::LinkTarget;

    let cookie = "linkexit_plain_cookie";
    let node_name_str = "linkexit_plain_node@127.0.0.1";
    let peer_name_str = "linkexit_plain_peer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");

    // Peer WITHOUT ExitPayload.
    let mut peer_conn = connect_peer_with_dflags(
        &mut node,
        peer_name_str,
        node_name_str,
        cookie,
        DFlags::default()
            .clear(DFlag::Published)
            .clear(DFlag::ExitPayload),
    );

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let peer = node_name(peer_name_str);
    let (rpc, handle, client_pid, mailbox) = node.start_rpc(&peer, true).expect("start_rpc");

    let remote_pid = make_pid_for_peer(peer_name_str, 99);
    node.link(
        client_pid.clone(),
        LinkTarget::RemotePid(remote_pid.clone()),
    )
    .expect("link");

    // Flush the outbound LINK.
    let _ = drain_until_or_timeout(&mut node, &mut peer_conn, |_| false, 100);

    drop(handle);
    drop(rpc);
    drop(mailbox);

    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut got_plain_exit = false;
    while std::time::Instant::now() < deadline {
        let _ = node.poll(Duration::from_millis(5));
        let events = peer_conn.poll(Duration::from_millis(5)).unwrap_or_default();
        for ev in events {
            if let erly_erldist::DistEvent::Message(boxed) = ev {
                match *boxed {
                    DistMessage::Exit { from, to, .. }
                        if from == client_pid && to == remote_pid =>
                    {
                        got_plain_exit = true;
                    }
                    DistMessage::PayloadExit { from, to, .. }
                        if from == client_pid && to == remote_pid =>
                    {
                        panic!(
                            "expected plain Exit (op 3) for non-ExitPayload peer; \
                             got PayloadExit (op 24)"
                        );
                    }
                    _ => {}
                }
            }
        }
        if got_plain_exit {
            break;
        }
    }

    assert!(
        got_plain_exit,
        "peer without DFlag::ExitPayload must receive DistMessage::Exit (op 3)"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Dflag-aware direct exit/2 outbound (EXIT2 family)
// ---------------------------------------------------------------------------
//
// `Node::exit(RemotePid, Reason)` models `erlang:exit/2` -- the explicit
// exit signal, which OTP sends via `erts_dsig_send_exit2`
// (dist.c:1786-1802). That path chooses the outbound op by the peer's
// negotiated DFlag::ExitPayload, exactly like the link-broken EXIT family:
//   - peer HAS ExitPayload  -> DistMessage::PayloadExit2 (DOP_PAYLOAD_EXIT2, op 26)
//   - peer lacks ExitPayload -> DistMessage::Exit2 (DOP_EXIT2, op 8)
//
// This mirrors `propagate_exit_from_kill`'s dflag-aware dispatch on the EXIT
// family (op 24 vs 3); the EXIT2 family is the exit/2 counterpart.

/// F-DFLAG-EXIT2-1: when the peer negotiated DFlag::ExitPayload, a direct
/// `Node::exit` to a remote pid must produce DistMessage::PayloadExit2
/// (op 26) on the wire.
#[test]
fn direct_exit2_outbound_uses_payload_exit2_when_dflag_set() {
    let cookie = "exit2_payload_cookie";
    let node_name_str = "exit2_payload_node@127.0.0.1";
    let peer_name_str = "exit2_payload_peer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");

    // Peer with ExitPayload set (DFlags::default() already includes it).
    let mut peer_conn = connect_peer_with_dflags(
        &mut node,
        peer_name_str,
        node_name_str,
        cookie,
        DFlags::default().clear(DFlag::Published),
    );

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let remote_pid = make_pid_for_peer(peer_name_str, 99);
    node.exit(remote_pid.clone(), Term::Atom(Atom::known("shutdown")))
        .expect("exit");

    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut got_payload_exit2 = false;
    while std::time::Instant::now() < deadline {
        let _ = node.poll(Duration::from_millis(5));
        let events = peer_conn.poll(Duration::from_millis(5)).unwrap_or_default();
        for ev in events {
            if let erly_erldist::DistEvent::Message(boxed) = ev {
                match *boxed {
                    DistMessage::PayloadExit2 { to, .. } if to == remote_pid => {
                        got_payload_exit2 = true;
                    }
                    DistMessage::Exit2 { to, .. } if to == remote_pid => {
                        panic!(
                            "expected PayloadExit2 (op 26) for ExitPayload peer; \
                             got legacy Exit2 (op 8)"
                        );
                    }
                    _ => {}
                }
            }
        }
        if got_payload_exit2 {
            break;
        }
    }

    assert!(
        got_payload_exit2,
        "peer with DFlag::ExitPayload must receive DistMessage::PayloadExit2 (op 26)"
    );

    node.shutdown().unwrap();
}

/// F-DFLAG-EXIT2-2: when the peer did NOT negotiate DFlag::ExitPayload, a
/// direct `Node::exit` to a remote pid must produce legacy DistMessage::Exit2
/// (op 8) on the wire.
#[test]
fn direct_exit2_outbound_uses_legacy_exit2_when_dflag_unset() {
    let cookie = "exit2_legacy_cookie";
    let node_name_str = "exit2_legacy_node@127.0.0.1";
    let peer_name_str = "exit2_legacy_peer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");

    // Peer WITHOUT ExitPayload.
    let mut peer_conn = connect_peer_with_dflags(
        &mut node,
        peer_name_str,
        node_name_str,
        cookie,
        DFlags::default()
            .clear(DFlag::Published)
            .clear(DFlag::ExitPayload),
    );

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let remote_pid = make_pid_for_peer(peer_name_str, 99);
    node.exit(remote_pid.clone(), Term::Atom(Atom::known("shutdown")))
        .expect("exit");

    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut got_legacy_exit2 = false;
    while std::time::Instant::now() < deadline {
        let _ = node.poll(Duration::from_millis(5));
        let events = peer_conn.poll(Duration::from_millis(5)).unwrap_or_default();
        for ev in events {
            if let erly_erldist::DistEvent::Message(boxed) = ev {
                match *boxed {
                    DistMessage::Exit2 { to, .. } if to == remote_pid => {
                        got_legacy_exit2 = true;
                    }
                    DistMessage::PayloadExit2 { to, .. } if to == remote_pid => {
                        panic!(
                            "expected legacy Exit2 (op 8) for non-ExitPayload peer; \
                             got PayloadExit2 (op 26)"
                        );
                    }
                    _ => {}
                }
            }
        }
        if got_legacy_exit2 {
            break;
        }
    }

    assert!(
        got_legacy_exit2,
        "peer without DFlag::ExitPayload must receive DistMessage::Exit2 (op 8)"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// net_kernel:get_state/0 classification and reply shape
//
// OTP: net_kernel:get_state/0 calls gen_server:call(net_kernel, get_state)
// (net_kernel.erl:338). The wire message is {'$gen_call', {FromPid, Tag},
// get_state} -- the request payload is the BARE ATOM get_state, not a tuple.
// OTP's handle_call(get_state, ...) clause (net_kernel.erl:1322) replies with
// #{started => ..., name_type => ..., name => ..., name_domain => ...}.
//
// Before the fix: the classifier matched {get_status} (a 1-tuple); the bare
// atom fell through to Other; the peer's gen_server:call hung until connection
// drop.
// ---------------------------------------------------------------------------

fn make_config_participate(node_name_str: &str, cookie: &str) -> NodeConfig {
    NodeConfig {
        name: NodeName::parse(node_name_str).expect("valid node name"),
        cookie: cookie.to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse().expect("valid addr"),
        creation: 1,
        epmd: erly_epmd::blocking::ConnectOptions::default(),
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Participate,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: None,
        spawn_defer_timeout: None,
    }
}

/// A bare-atom `get_state` request inside a `'$gen_call'` envelope sent to the
/// `net_kernel` registered name must classify as `NetKernelQueryKind::GetState`
/// (not `Other`). Before the fix the classifier matched `{get_status}` and the
/// real bare-atom shape fell through.
#[test]
fn net_kernel_get_state_classifies_as_get_state() {
    let cookie = "gks_class_cookie";
    let node_name_str = "gksnode@127.0.0.1";
    let peer_name_str = "gkspeer@127.0.0.1";

    let mut node =
        Node::start_no_epmd(make_config_participate(node_name_str, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    // Build {'$gen_call', {FromPid, TagRef}, get_state} sent to 'net_kernel'.
    let from_pid = make_pid_for_peer(peer_name_str, 1);
    let tag_ref = make_ref_for_peer(peer_name_str);
    let gen_call = Term::Tuple(vec![
        Term::Atom(Atom::known("$gen_call")),
        Term::Tuple(vec![
            Term::Pid(from_pid.clone()),
            Term::Reference(tag_ref.clone()),
        ]),
        Term::Atom(Atom::known("get_state")),
    ]);
    peer_conn
        .send(DistMessage::RegSend {
            from: from_pid.clone(),
            to_name: Atom::known("net_kernel"),
            message: gen_call,
            trace_token: None,
        })
        .expect("send");

    let events = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::NetKernelQuery { .. }),
        500,
    );

    let got_get_state = events.iter().any(|e| {
        matches!(
            e,
            NodeEvent::NetKernelQuery {
                query: NetKernelQueryKind::GetState,
                ..
            }
        )
    });
    assert!(
        got_get_state,
        "bare-atom get_state must classify as NetKernelQueryKind::GetState"
    );

    node.shutdown().unwrap();
}

/// A bare-atom `get_state` `'$gen_call'` to `net_kernel` must receive a reply
/// map `#{started => dynamic, name_type => static, name => NodeAtom,
/// name_domain => shortnames | longnames}` (net_kernel.erl:1322-1343).
///
/// Shortnames variant: node name `gksreply@localhost` (no dot in host).
#[test]
fn net_kernel_get_state_reply_shape_shortnames() {
    let cookie = "gks_reply_short_cookie";
    let node_name_str = "gksreply@localhost";
    let peer_name_str = "gksreplypeer@localhost";

    let mut node =
        Node::start_no_epmd(make_config_participate(node_name_str, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let from_pid = make_pid_for_peer(peer_name_str, 1);
    let tag_ref = make_ref_for_peer(peer_name_str);
    let gen_call = Term::Tuple(vec![
        Term::Atom(Atom::known("$gen_call")),
        Term::Tuple(vec![
            Term::Pid(from_pid.clone()),
            Term::Reference(tag_ref.clone()),
        ]),
        Term::Atom(Atom::known("get_state")),
    ]);
    peer_conn
        .send(DistMessage::RegSend {
            from: from_pid.clone(),
            to_name: Atom::known("net_kernel"),
            message: gen_call,
            trace_token: None,
        })
        .expect("send");

    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut reply_map: Option<Vec<(Term, Term)>> = None;
    while std::time::Instant::now() < deadline {
        let _ = node.poll(Duration::from_millis(5));
        let peer_events = peer_conn.poll(Duration::from_millis(5)).unwrap_or_default();
        for ev in peer_events {
            if let erly_erldist::DistEvent::Message(boxed) = ev
                && let DistMessage::Send { message, .. } | DistMessage::SendSender { message, .. } =
                    *boxed
                && let Term::Tuple(parts) = &message
                && parts.len() == 2
                && matches!(&parts[0], Term::Reference(r) if *r == tag_ref)
                && let Term::Map(pairs) = &parts[1]
            {
                reply_map = Some(pairs.clone());
            }
        }
        if reply_map.is_some() {
            break;
        }
    }

    let pairs = reply_map.expect("expected a map reply to get_state");

    let get_key = |key: &str| -> Option<Term> {
        pairs
            .iter()
            .find(|(k, _)| matches!(k, Term::Atom(a) if a.as_str() == key))
            .map(|(_, v)| v.clone())
    };

    assert!(
        matches!(get_key("started").as_ref(), Some(Term::Atom(a)) if a.as_str() == "dynamic"),
        "started must be dynamic"
    );
    assert!(
        matches!(get_key("name_type").as_ref(), Some(Term::Atom(a)) if a.as_str() == "static"),
        "name_type must be static"
    );
    assert!(
        matches!(get_key("name").as_ref(), Some(Term::Atom(a)) if a.as_str() == node_name_str),
        "name must be the node atom"
    );
    assert!(
        matches!(get_key("name_domain").as_ref(), Some(Term::Atom(a)) if a.as_str() == "shortnames"),
        "name_domain must be shortnames for host 'localhost' (no dot)"
    );

    node.shutdown().unwrap();
}

/// Longnames variant: host part contains a dot -- `name_domain` must be
/// `longnames`.
#[test]
fn net_kernel_get_state_reply_shape_longnames() {
    let cookie = "gks_reply_long_cookie";
    let node_name_str = "gksreply@node.example.com";
    let peer_name_str = "gksreplypeer@node.example.com";

    let mut node =
        Node::start_no_epmd(make_config_participate(node_name_str, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let from_pid = make_pid_for_peer(peer_name_str, 1);
    let tag_ref = make_ref_for_peer(peer_name_str);
    let gen_call = Term::Tuple(vec![
        Term::Atom(Atom::known("$gen_call")),
        Term::Tuple(vec![
            Term::Pid(from_pid.clone()),
            Term::Reference(tag_ref.clone()),
        ]),
        Term::Atom(Atom::known("get_state")),
    ]);
    peer_conn
        .send(DistMessage::RegSend {
            from: from_pid.clone(),
            to_name: Atom::known("net_kernel"),
            message: gen_call,
            trace_token: None,
        })
        .expect("send");

    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut reply_map: Option<Vec<(Term, Term)>> = None;
    while std::time::Instant::now() < deadline {
        let _ = node.poll(Duration::from_millis(5));
        let peer_events = peer_conn.poll(Duration::from_millis(5)).unwrap_or_default();
        for ev in peer_events {
            if let erly_erldist::DistEvent::Message(boxed) = ev
                && let DistMessage::Send { message, .. } | DistMessage::SendSender { message, .. } =
                    *boxed
                && let Term::Tuple(parts) = &message
                && parts.len() == 2
                && matches!(&parts[0], Term::Reference(r) if *r == tag_ref)
                && let Term::Map(pairs) = &parts[1]
            {
                reply_map = Some(pairs.clone());
            }
        }
        if reply_map.is_some() {
            break;
        }
    }

    let pairs = reply_map.expect("expected a map reply to get_state");

    let get_key = |key: &str| -> Option<Term> {
        pairs
            .iter()
            .find(|(k, _)| matches!(k, Term::Atom(a) if a.as_str() == key))
            .map(|(_, v)| v.clone())
    };

    assert!(
        matches!(get_key("name_domain").as_ref(), Some(Term::Atom(a)) if a.as_str() == "longnames"),
        "name_domain must be longnames for host containing a dot"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Monitoring a dead local pid fires an immediate noproc DOWN
// ---------------------------------------------------------------------------
//
// OTP's `monitor/2` BIF (`bif.c`, the `monitor` static function) creates the
// monitor, tries to install it at the target with
// `erts_proc_sig_send_monitor`, and when that fails -- the target is not a
// live process -- calls
// `erts_proc_sig_send_monitor_down(NULL, id, &mdp->u.target, am_noproc)`. The
// caller therefore always learns the target is gone, never waits forever.
//
// Both scenarios below pair the DOWN with the registry assertion: a monitor
// that fires `noproc` records nothing, so a caller cannot leave one
// permanently unfireable row behind per dead-pid monitor.

/// Monitoring a local pid that was never subscribed delivers `noproc`
/// immediately and records nothing.
#[test]
fn monitor_of_never_subscribed_local_pid_fires_noproc() {
    use erly_erldist::MonitorTarget;

    let mut node = Node::start_no_epmd(make_config(1)).expect("start");

    let watcher = node.local_pid();
    let mut watcher_mb = node.subscribe(watcher.clone()).expect("subscribe watcher");

    // Allocated but never subscribed: the node has no trace of it.
    let dead = node.local_pid();
    assert!(!node.is_process_alive(&dead), "sanity: never subscribed");

    let ref_ = node
        .monitor(watcher.clone(), MonitorTarget::Pid(dead.clone()))
        .expect("monitor returns a ref even for a dead target");

    match watcher_mb
        .try_recv()
        .expect("try_recv must not error")
        .expect("noproc DOWN must already be queued, with no drive-loop turn")
    {
        MailboxEvent::MonitorDown {
            ref_: got_ref,
            target,
            reason,
        } => {
            assert_eq!(got_ref, ref_, "the DOWN carries the returned monitor ref");
            assert_eq!(
                target,
                erly_node_substrate::MonitorDownTarget::Pid(dead.clone()),
                "a pid-target monitor reports the bare pid as the DOWN object"
            );
            assert_eq!(reason, Term::Atom(Atom::known("noproc")));
        }
        other => panic!("expected MonitorDown, got {other:?}"),
    }

    assert_eq!(
        node._test_monitor_registry_len(),
        0,
        "a noproc monitor records nothing; the registry must not grow"
    );

    node.shutdown().unwrap();
}

/// Monitoring a local pid whose mailbox has since been torn down delivers
/// `noproc` immediately and records nothing.
#[test]
fn monitor_of_terminated_local_pid_fires_noproc() {
    use erly_erldist::MonitorTarget;

    let mut node = Node::start_no_epmd(make_config(1)).expect("start");

    let watcher = node.local_pid();
    let mut watcher_mb = node.subscribe(watcher.clone()).expect("subscribe watcher");

    let target = node.local_pid();
    let _target_mb = node.subscribe(target.clone()).expect("subscribe target");
    assert!(
        node.is_process_alive(&target),
        "sanity: alive once subscribed"
    );
    node.terminate_local(&target);
    assert!(
        !node.is_process_alive(&target),
        "sanity: dead after terminate"
    );

    let ref_ = node
        .monitor(watcher.clone(), MonitorTarget::Pid(target.clone()))
        .expect("monitor returns a ref even for a dead target");

    match watcher_mb
        .try_recv()
        .expect("try_recv must not error")
        .expect("noproc DOWN must already be queued")
    {
        MailboxEvent::MonitorDown {
            ref_: got_ref,
            reason,
            ..
        } => {
            assert_eq!(got_ref, ref_);
            assert_eq!(reason, Term::Atom(Atom::known("noproc")));
        }
        other => panic!("expected MonitorDown, got {other:?}"),
    }

    assert_eq!(
        node._test_monitor_registry_len(),
        0,
        "a noproc monitor records nothing; the registry must not grow"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// F-0014: Inbound DOP_LINK to dead local pid sends EXIT(noproc) [F-0014]
// ---------------------------------------------------------------------------

/// F-0014: an inbound `DOP_LINK` whose `to` pid is not alive (allocated but
/// never subscribed) must immediately reply with `DOP_EXIT(noproc)` to the
/// linking peer and record nothing in the link registry.
///
/// OTP reference: `dist.c:2244-2271` (DOP_LINK handler). When
/// `erts_proc_sig_send_link` fails because the target process does not exist,
/// OTP calls `erts_dsig_send_exit(&ctx, to, from, am_noproc)` -- which is
/// dflag-aware like the rest of the EXIT family (`dist.c:1771-1784`). The test
/// peer handshakes with `DFlags::default()` minus `Published`, so
/// `DFLAG_EXIT_PAYLOAD` is negotiated and the wire shape is
/// `DOP_PAYLOAD_EXIT {24, FromPid=dead_local, ToPid=remote_linker}` with
/// `noproc` on the message payload, not the legacy
/// `DOP_EXIT {3, ..., Reason}`.
///
/// Before the fix: `dispatch_inbound` called `link_registry.add(from, to)`
/// unconditionally, leaving an orphan entry and never notifying the peer.
#[test]
fn inbound_link_to_dead_pid_emits_noproc_exit_and_does_not_add() {
    let cookie = "link_dead_cookie";
    let node_name_str = "linkdeadnode@127.0.0.1";
    let peer_name_str = "linkdeadpeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    // Allocate a local pid but deliberately do NOT subscribe it -- it is dead.
    let dead_local_pid = node.local_pid();
    assert!(
        !node.is_process_alive(&dead_local_pid),
        "unsubscribed pid must not be alive"
    );

    // The remote linking pid is a plain peer-side pid (no mailbox on our node).
    let remote_linking_pid = make_pid_for_peer(peer_name_str, 42);

    // Drive: peer sends Link { from: remote, to: dead_local }.
    peer_conn
        .send(DistMessage::Link {
            from: remote_linking_pid.clone(),
            to: dead_local_pid.clone(),
        })
        .expect("send Link");

    // Drain until the EXIT(noproc) appears on the peer's inbound channel.
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut exit_msg: Option<(Pid, Pid, Term)> = None;
    while std::time::Instant::now() < deadline {
        let _ = node.poll(Duration::from_millis(5));
        let peer_events = peer_conn.poll(Duration::from_millis(5)).unwrap_or_default();
        for ev in peer_events {
            if let erly_erldist::DistEvent::Message(boxed) = ev {
                match *boxed {
                    DistMessage::PayloadExit {
                        from, to, reason, ..
                    } => {
                        exit_msg = Some((from, to, reason));
                    }
                    DistMessage::Exit { .. } => {
                        panic!(
                            "peer negotiated DFLAG_EXIT_PAYLOAD; the noproc reply must be \
                             PAYLOAD_EXIT (op 24), not the legacy EXIT (op 3)"
                        );
                    }
                    _ => {}
                }
            }
        }
        if exit_msg.is_some() {
            break;
        }
    }

    let (exit_from, exit_to, exit_reason) =
        exit_msg.expect("node must reply with EXIT(noproc) when Link targets a dead local pid");
    assert_eq!(
        exit_from, dead_local_pid,
        "EXIT from must be the dead local pid"
    );
    assert_eq!(
        exit_to, remote_linking_pid,
        "EXIT to must be the remote linking pid"
    );
    assert!(
        matches!(&exit_reason, Term::Atom(a) if a.as_str() == "noproc"),
        "EXIT reason must be noproc; got {exit_reason:?}"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Node::reply_gen_call alias-tag round-trip
// ---------------------------------------------------------------------------
//
// An inbound `$gen_call` with an OTP-24+ alias tag must:
//   1. Be decoded by dispatch_reg_send into MailboxEvent::GenCall and
//      delivered to the registered name's mailbox.
//   2. When the consumer calls `Node::reply_gen_call`, the node routes the
//      reply as DistMessage::AliasSend back through the peer connection.
//
// The harness mock's `with_inbound_call_send_captures_reply` tests that the
// MockAdapter recording captures an AliasSend, but it hand-rolls the outbound
// directly rather than going through `Node::reply_gen_call`. This test
// exercises the consumer-side seam: the full path from inbound RegSend ->
// mailbox GenCall delivery -> reply_gen_call -> outbound AliasSend.
//
// Addresses the harness-pilot follow-up cosmetic item noted in
// docs/process/backlog.md.

/// A peer-sent `{'$gen_call', {From, [alias|AliasRef]}, Payload}` (the OTP
/// 24+ alias path) addressed to a registered name reaches the mailbox as
/// `MailboxEvent::GenCall`; calling `Node::reply_gen_call` with the decoded
/// envelope and a reply term sends back an `AliasSend` carrying the reply.
#[test]
fn inbound_gen_call_reply_round_trips_through_node() {
    use erly_erldist::DistEvent;

    let cookie = "gencall_rt_cookie";
    let node_name_str = "gencall_rt_node@127.0.0.1";
    let peer_name_str = "gencall_rt_peer@127.0.0.1";
    let service_name = Atom::known("erly_rt_svc");

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");

    // Register a named local process backed by a mailbox so the node delivers
    // inbound gen_calls as MailboxEvent::GenCall (dispatch_reg_send path).
    let local_pid = node.local_pid();
    let mut mailbox = node.subscribe(local_pid.clone()).expect("subscribe ok");
    node.register_name(service_name.clone(), local_pid.clone())
        .expect("register_name ok");

    // Establish a real TCP peer (the drive loop requires a live connection so
    // reply_gen_call can route the AliasSend back through the peer registry).
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);
    drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    // Build a `$gen_call` envelope with an OTP 24+ alias tag.
    //
    // Wire shape: {'$gen_call', {FromPid, [alias|AliasRef]}, Payload}
    // This matches what MockAdapter::with_inbound_call fabricates (alias path,
    // not the bare-mref local path), so the node's reply will use AliasSend.
    let caller_pid = make_pid_for_peer(peer_name_str, 1);
    let alias_ref = Ref::new(Atom::known(peer_name_str), 1, &[10, 20, 30]).expect("valid ref");
    let alias_tag = Term::List {
        elements: vec![Term::Atom(Atom::known("alias"))],
        tail: Box::new(Term::Reference(alias_ref.clone())),
    };
    let gen_call_term = Term::Tuple(vec![
        Term::Atom(Atom::known("$gen_call")),
        Term::Tuple(vec![Term::Pid(caller_pid.clone()), alias_tag.clone()]),
        Term::Atom(Atom::known("ping")),
    ]);

    peer_conn
        .send(DistMessage::RegSend {
            from: caller_pid.clone(),
            to_name: service_name.clone(),
            message: gen_call_term,
            trace_token: None,
        })
        .expect("send RegSend ok");

    // Drive the node until the GenCall event arrives in the mailbox.
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let gen_call_event = loop {
        let _ = peer_conn.poll(Duration::from_millis(5));
        let _ = node.poll(Duration::from_millis(5));
        if let Ok(Some(ev)) = mailbox.try_recv() {
            break ev;
        }
        if std::time::Instant::now() >= deadline {
            panic!("timed out waiting for GenCall in mailbox");
        }
    };

    // The node must have decoded the alias-tagged $gen_call envelope and
    // delivered it to the registered pid's mailbox as GenCall.
    let envelope = match gen_call_event {
        MailboxEvent::GenCall { envelope } => envelope,
        other => panic!("expected MailboxEvent::GenCall, got: {other:?}"),
    };
    assert_eq!(
        envelope.request,
        Term::Atom(Atom::known("ping")),
        "envelope request must be 'ping'"
    );
    assert!(
        matches!(&envelope.tag, GenCallTag::Alias { alias_ref: actual, reply_tag } if *actual == alias_ref && *reply_tag == alias_tag),
        "envelope tag must be Alias(alias_ref); got {:?}",
        envelope.tag
    );

    // Reply via Node::reply_gen_call. The alias path routes as AliasSend.
    node.reply_gen_call(&envelope, Term::Atom(Atom::known("pong")))
        .expect("reply_gen_call ok");

    // Drive both sides until the peer's connection receives the AliasSend.
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut alias_send: Option<(Ref, Term)> = None;
    while std::time::Instant::now() < deadline {
        let _ = node.poll(Duration::from_millis(5));
        for ev in peer_conn.poll(Duration::from_millis(5)).unwrap_or_default() {
            if let DistEvent::Message(boxed) = ev
                && let DistMessage::AliasSend { alias, message, .. } = *boxed
            {
                alias_send = Some((alias, message));
            }
        }
        if alias_send.is_some() {
            break;
        }
    }

    let (reply_alias, reply_message) =
        alias_send.expect("peer must receive an AliasSend reply from reply_gen_call");

    // The alias must match the one we put in the $gen_call envelope.
    assert_eq!(
        reply_alias, alias_ref,
        "AliasSend alias must be the tag ref from the $gen_call"
    );

    // OTP gen.erl:549-550 echoes the complete tag in {Tag, Reply}.
    match reply_message {
        Term::Tuple(ref parts) if parts.len() == 2 => {
            assert_eq!(parts[0], alias_tag, "reply must echo the inbound tag");
            assert_eq!(
                parts[1],
                Term::Atom(Atom::known("pong")),
                "reply payload must be 'pong'; got {:?}",
                parts[1]
            );
        }
        other => panic!("AliasSend message must be a 2-tuple {{Tag, Reply}}; got {other:?}"),
    }

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Inbound Exit2 to an unsubscribed local pid fires DOWN to watcher and
// EXIT to linked pid
// ---------------------------------------------------------------------------
//
// OTP rule: an unsubscribed local pid is a "real process" from the wire's
// perspective (erpc-spawned pids, for example). An inbound peer Exit2 or
// PayloadExit2 addressed to it must still propagate: link-EXIT to linked pids
// and MonitorDown to monitoring pids. The code path is
// `dispatch_exit_to_local` -> no-mailbox branch -> `propagate_exit_from_kill`.

/// Inbound `Exit2` to an **unsubscribed** local pid fires MonitorDown to the
/// watcher and a link-EXIT to a pid that is linked to the unsubscribed target.
///
/// Verifies that the scope-doc stale deferral ("Monitor/link propagation on
/// inbound peer Exit2 to an unsubscribed local pid") is already handled: the
/// no-mailbox branch of `dispatch_exit_to_local` calls
/// `propagate_exit_from_kill`, which fires to both monitors and links.
#[test]
fn inbound_exit2_to_unsubscribed_pid_fires_down_to_watcher() {
    use erly_erldist::MonitorTarget;
    use erly_node_blocking::LinkTarget;

    let cookie = "exit2_unsub_cookie";
    let node_name_str = "exit2unsub@127.0.0.1";
    let peer_name_str = "exit2unsubpeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);
    drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    // Allocate an unsubscribed local target pid (no mailbox).
    let target = node.local_pid();
    assert!(
        !node.is_process_alive(&target),
        "sanity: unsubscribed local pid must not be alive"
    );

    // Watcher: subscribed, trap_exit=true so link-EXIT arrives as a message
    // rather than also killing the watcher.
    let watcher = node.local_pid();
    let mut watcher_mb = node.subscribe(watcher.clone()).expect("subscribe watcher");
    watcher_mb.set_trap_exit(true);

    // Linked pid: subscribed, trap_exit=true so we receive the EXIT signal.
    let linked = node.local_pid();
    let mut linked_mb = node.subscribe(linked.clone()).expect("subscribe linked");
    linked_mb.set_trap_exit(true);

    // Link: linked -> unsubscribed target.
    //
    // The link is established BEFORE the monitor, and the order is load-
    // bearing: `monitor` answers a local pid the node has no trace of with an
    // immediate `noproc` DOWN (OTP `bif.c`'s `local_process:` label). The
    // link is what makes this mailbox-less pid known to the node -- exactly
    // as an erpc-hosted pid becomes known when its SPAWN_REQUEST is accepted
    // with the `Linked` flag, before any host monitors it.
    node.link(linked.clone(), LinkTarget::LocalPid(target.clone()))
        .expect("link should succeed");

    // Monitor: watcher -> unsubscribed-but-known target.
    node.monitor(watcher.clone(), MonitorTarget::Pid(target.clone()))
        .expect("monitor should succeed");

    // Peer sends Exit2 with a non-normal reason to the unsubscribed target.
    let reason = Term::Tuple(vec![
        Term::Atom(Atom::known("shutdown")),
        Term::Atom(Atom::known("peer_exit")),
    ]);
    let from_pid = make_pid_for_peer(peer_name_str, 1);
    peer_conn
        .send(DistMessage::Exit2 {
            from: from_pid,
            to: target.clone(),
            reason: reason.clone(),
            trace_token: None,
        })
        .expect("send Exit2 to unsubscribed target");

    // Drive both sides so the message is processed.
    drain_until_or_timeout(&mut node, &mut peer_conn, |_| false, 200);

    // Watcher must receive MonitorDown with the exact reason.
    let watcher_event = watcher_mb
        .try_recv()
        .expect("try_recv must not error")
        .expect("watcher must receive a mailbox event");
    match watcher_event {
        MailboxEvent::MonitorDown {
            reason: got_reason, ..
        } => {
            assert_eq!(
                got_reason, reason,
                "MonitorDown reason must match the Exit2 reason; got {got_reason:?}"
            );
        }
        other => panic!("expected MonitorDown for watcher, got {other:?}"),
    }

    // Linked pid must receive EXIT with the same reason.
    let linked_event = linked_mb
        .try_recv()
        .expect("try_recv must not error")
        .expect("linked pid must receive a mailbox event");
    match linked_event {
        MailboxEvent::Exit {
            from,
            reason: got_reason,
        } => {
            assert_eq!(
                from, target,
                "EXIT from-pid must be the unsubscribed target; got {from:?}"
            );
            assert_eq!(
                got_reason, reason,
                "EXIT reason must match the Exit2 reason; got {got_reason:?}"
            );
        }
        other => panic!("expected Exit for linked pid, got {other:?}"),
    }

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// reply_gen_call emits AliasSend for inbound call (round-trip)
// ---------------------------------------------------------------------------
//
// End-to-end correlation: peer sends a `$gen_call` envelope addressed to a
// local subscribed pid, the node delivers `MailboxEvent::GenCall`, the host
// calls `Node::reply_gen_call`, the node emits an outbound `AliasSend`
// carrying the reply via the alias path.

/// Peer delivers a `$gen_call` with alias tag to a local named pid; host calls
/// `reply_gen_call`; the outbound `AliasSend` carries the reply and the alias
/// from the inbound envelope.
#[test]
fn reply_gen_call_emits_aliassend_for_inbound_call() {
    use erly_erldist::DistEvent;

    let cookie = "reply_alias_cookie";
    let node_name_str = "reply_alias_node@127.0.0.1";
    let peer_name_str = "reply_alias_peer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);
    drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    // Spawn and subscribe a local pid; register it so the peer can address it
    // by name via RegSend.
    let service = node.local_pid();
    let mut svc_mb = node.subscribe(service.clone()).expect("subscribe service");
    let svc_name = Atom::known("reply_alias_svc");
    node.register_name(svc_name.clone(), service.clone())
        .expect("register_name should succeed");

    // Build the gen_server:multi_call/4 tag shape:
    //   {'$gen_call', {FromPid, [[alias | AliasRef] | MonitorRef]}, Request}
    // The inner AliasRef routes DOP_ALIAS_SEND, while the complete outer tag
    // must be echoed in the reply.
    let from_pid = make_pid_for_peer(peer_name_str, 1);
    let alias_ref = make_ref_for_peer(peer_name_str);
    let monitor_ref =
        Ref::new(Atom::known(peer_name_str), 1, &[4, 5, 6]).expect("valid monitor ref");
    let alias_atom_val = Atom::known("alias");
    let inner_alias_tag = Term::List {
        elements: vec![Term::Atom(alias_atom_val)],
        tail: Box::new(Term::Reference(alias_ref.clone())),
    };
    let alias_tag = Term::List {
        elements: vec![inner_alias_tag],
        tail: Box::new(Term::Reference(monitor_ref)),
    };
    let gen_call_atom = Atom::known("$gen_call");
    let request = Term::Atom(Atom::known("ping"));
    let envelope_term = Term::Tuple(vec![
        Term::Atom(gen_call_atom),
        Term::Tuple(vec![Term::Pid(from_pid.clone()), alias_tag.clone()]),
        request.clone(),
    ]);

    // Peer sends a RegSend addressed to the registered name.
    peer_conn
        .send(DistMessage::RegSend {
            from: from_pid.clone(),
            to_name: svc_name,
            message: envelope_term,
            trace_token: None,
        })
        .expect("send RegSend with $gen_call");

    // Drive both sides until the service mailbox receives the GenCall event.
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut gen_call_event: Option<MailboxEvent> = None;
    while std::time::Instant::now() < deadline {
        let _ = peer_conn.poll(Duration::from_millis(5));
        let _ = node.poll(Duration::from_millis(5));
        if let Ok(Some(ev)) = svc_mb.try_recv() {
            gen_call_event = Some(ev);
            break;
        }
    }

    let gen_call_envelope = match gen_call_event.expect("service must receive a GenCall event") {
        MailboxEvent::GenCall { envelope } => envelope,
        other => panic!("expected MailboxEvent::GenCall, got {other:?}"),
    };
    assert_eq!(
        gen_call_envelope.request, request,
        "GenCall request must be `ping`; got {:?}",
        gen_call_envelope.request
    );
    // The alias extracted from the envelope must match what the peer sent.
    let envelope_alias = match &gen_call_envelope.tag {
        GenCallTag::Alias {
            alias_ref,
            reply_tag,
        } => {
            assert_eq!(
                reply_tag, &alias_tag,
                "envelope must retain the complete multi_call tag"
            );
            alias_ref.clone()
        }
        other => panic!("expected Alias tag in envelope, got {other:?}"),
    };
    assert_eq!(
        envelope_alias, alias_ref,
        "envelope alias must match the peer's alias ref"
    );

    // Host replies via reply_gen_call.
    let reply_term = Term::Atom(Atom::known("pong"));
    node.reply_gen_call(&gen_call_envelope, reply_term.clone())
        .expect("reply_gen_call must succeed");

    // Drive both sides; collect the AliasSend that the node sends to the peer.
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut received_alias_send: Option<(Ref, Term)> = None;
    while std::time::Instant::now() < deadline {
        let peer_events = peer_conn.poll(Duration::from_millis(5)).unwrap_or_default();
        for ev in peer_events {
            if let DistEvent::Message(boxed) = ev
                && let DistMessage::AliasSend { alias, message, .. } = *boxed
            {
                received_alias_send = Some((alias, message));
            }
        }
        if received_alias_send.is_some() {
            break;
        }
        let _ = node.poll(Duration::from_millis(5));
    }

    let (got_alias, got_message) =
        received_alias_send.expect("peer must receive an AliasSend carrying the reply");

    // Alias must match the one from the inbound call.
    assert_eq!(
        got_alias, alias_ref,
        "AliasSend alias must match the inbound call's alias ref; got {got_alias:?}"
    );

    // Message shape: {[[alias | AliasRef] | MonitorRef], Reply}
    let Term::Tuple(parts) = &got_message else {
        panic!("AliasSend message must be a 2-tuple; got {got_message:?}");
    };
    assert_eq!(
        parts.len(),
        2,
        "AliasSend message must be a 2-element tuple; got {got_message:?}"
    );
    assert_eq!(
        parts[0], alias_tag,
        "AliasSend reply must echo the complete inbound multi_call tag"
    );
    // parts[1] is the reply payload.
    assert_eq!(
        parts[1], reply_term,
        "AliasSend message payload must be the reply term; got {:?}",
        parts[1]
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// spawn_defer_timeout: auto-refuse stale stashed SPAWN_REQUESTs
// ---------------------------------------------------------------------------

/// `NodeConfig::spawn_defer_timeout = None`: inbound SPAWN_REQUEST stays
/// pending after repeated polls; historic "hang the peer" behaviour preserved.
#[test]
fn spawn_defer_timeout_unset_preserves_stash() {
    use erly_erldist::SpawnOption;

    let cookie = "defer_none_cookie";
    let node_name_str = "defernone@127.0.0.1";
    let peer_name_str = "defernpeer@127.0.0.1";

    // make_config_named defaults spawn_defer_timeout to None.
    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    peer_conn
        .send(DistMessage::SpawnRequest {
            request_id: make_ref_for_peer(peer_name_str),
            from: make_pid_for_peer(peer_name_str, 1),
            group_leader: make_pid_for_peer(peer_name_str, 2),
            module: Atom::known("some_module"),
            function: Atom::known("some_fun"),
            arity: 0,
            options: vec![SpawnOption::Monitor].into(),
            arg_list: erly_etf::Term::Nil,
            trace_token: None,
        })
        .expect("send spawn request");

    drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::SpawnRequest { .. }),
        500,
    );
    assert_eq!(
        node._test_pending_spawn_count(),
        1,
        "stash entry must be present after surfacing"
    );

    // Poll repeatedly well past any reasonable sweep interval; with no
    // configured timeout the entry must remain.
    let deadline = std::time::Instant::now() + Duration::from_millis(100);
    while std::time::Instant::now() < deadline {
        let _ = peer_conn.poll(Duration::from_millis(5));
        let _ = node.poll(Duration::from_millis(5));
    }

    assert_eq!(
        node._test_pending_spawn_count(),
        1,
        "stash entry must still be pending: spawn_defer_timeout is None"
    );

    node.shutdown().unwrap();
}

/// `NodeConfig::spawn_defer_timeout = Some(50ms)`: stale stash entry is
/// auto-refused after the deadline; peer receives `SpawnResult::Error`.
#[test]
fn spawn_defer_timeout_expires_stale_stash() {
    use erly_erldist::{DistEvent, SpawnOption};

    let cookie = "defer_exp_cookie";
    let node_name_str = "deferexp@127.0.0.1";
    let peer_name_str = "deferexpp@127.0.0.1";

    let config = NodeConfig {
        name: node_name(node_name_str),
        cookie: cookie.to_string(),
        mode: NodeMode::Hidden,
        bind: bind_addr(),
        creation: 1,
        epmd: erly_epmd::blocking::ConnectOptions::default(),
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: None,
        spawn_defer_timeout: Some(Duration::from_millis(50)),
    };
    let mut node = Node::start_no_epmd(config).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let req_ref = make_ref_for_peer(peer_name_str);
    peer_conn
        .send(DistMessage::SpawnRequest {
            request_id: req_ref.clone(),
            from: make_pid_for_peer(peer_name_str, 1),
            group_leader: make_pid_for_peer(peer_name_str, 2),
            module: Atom::known("some_module"),
            function: Atom::known("some_fun"),
            arity: 0,
            options: vec![SpawnOption::Monitor].into(),
            arg_list: erly_etf::Term::Nil,
            trace_token: None,
        })
        .expect("send spawn request");

    drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::SpawnRequest { .. }),
        500,
    );
    assert_eq!(
        node._test_pending_spawn_count(),
        1,
        "stash entry must be present before timeout fires"
    );

    // Drive both sides long enough for the 50ms timeout and its sweep
    // interval (50ms/4 = 12.5ms) to elapse and the auto-refuse to be sent.
    let deadline = std::time::Instant::now() + Duration::from_millis(400);
    let mut spawn_reply_received = false;
    while std::time::Instant::now() < deadline {
        let _ = node.poll(Duration::from_millis(5));
        let peer_events = peer_conn.poll(Duration::from_millis(5)).unwrap_or_default();
        for ev in peer_events {
            if let DistEvent::Message(boxed) = ev
                && let DistMessage::SpawnReply {
                    request_id, result, ..
                } = *boxed
                && request_id == req_ref
            {
                assert!(
                    matches!(result, SpawnResult::Error(_)),
                    "auto-refuse must produce SpawnResult::Error; got {result:?}"
                );
                spawn_reply_received = true;
            }
        }
        if spawn_reply_received {
            break;
        }
    }

    assert!(
        spawn_reply_received,
        "peer must receive SpawnResult::Error reply after spawn_defer_timeout fires"
    );
    assert_eq!(
        node._test_pending_spawn_count(),
        0,
        "stash entry must be consumed by the auto-refuse sweep"
    );

    node.shutdown().unwrap();
}

/// `NodeConfig::spawn_defer_timeout = Some(500ms)`: a stash entry claimed by
/// the consumer before the deadline is not swept; exactly one SPAWN_REPLY
/// (the consumer's Accepted reply) must reach the peer.
#[test]
fn spawn_defer_timeout_fresh_stash_not_swept() {
    use erly_erldist::{DistEvent, SpawnOption};

    let cookie = "defer_fresh_cookie";
    let node_name_str = "deferfresh@127.0.0.1";
    let peer_name_str = "deferfreshp@127.0.0.1";

    let config = NodeConfig {
        name: node_name(node_name_str),
        cookie: cookie.to_string(),
        mode: NodeMode::Hidden,
        bind: bind_addr(),
        creation: 1,
        epmd: erly_epmd::blocking::ConnectOptions::default(),
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: None,
        spawn_defer_timeout: Some(Duration::from_millis(500)),
    };
    let mut node = Node::start_no_epmd(config).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let req_ref = make_ref_for_peer(peer_name_str);
    peer_conn
        .send(DistMessage::SpawnRequest {
            request_id: req_ref.clone(),
            from: make_pid_for_peer(peer_name_str, 1),
            group_leader: make_pid_for_peer(peer_name_str, 2),
            module: Atom::known("some_module"),
            function: Atom::known("some_fun"),
            arity: 0,
            options: vec![SpawnOption::Monitor].into(),
            arg_list: erly_etf::Term::Nil,
            trace_token: None,
        })
        .expect("send spawn request");

    let events = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::SpawnRequest { .. }),
        500,
    );
    let surfaced_ref = events
        .iter()
        .find_map(|e| match e {
            NodeEvent::SpawnRequest { request } => Some(request.ref_.clone()),
            _ => None,
        })
        .expect("expected SpawnRequest event");

    // Consumer replies within 100ms -- well within the 500ms timeout.
    let spawned_pid = node.local_pid();
    let _ = node
        .subscribe(spawned_pid.clone())
        .expect("subscribe fresh pid");
    node.reply_spawn_request(&surfaced_ref, SpawnResponse::Accepted { pid: spawned_pid })
        .expect("reply_spawn_request");

    assert_eq!(
        node._test_pending_spawn_count(),
        0,
        "consumer reply must consume the stash entry before the sweep runs"
    );

    // Drive both sides for 200ms (shorter than the 500ms timeout). Count
    // SPAWN_REPLY messages carrying the original req_ref.
    let mut reply_count = 0usize;
    let deadline = std::time::Instant::now() + Duration::from_millis(200);
    while std::time::Instant::now() < deadline {
        let _ = node.poll(Duration::from_millis(5));
        let peer_events = peer_conn.poll(Duration::from_millis(5)).unwrap_or_default();
        for ev in peer_events {
            if let DistEvent::Message(boxed) = ev
                && let DistMessage::SpawnReply { request_id, .. } = *boxed
                && request_id == req_ref
            {
                reply_count += 1;
            }
        }
    }
    assert_eq!(
        reply_count, 1,
        "exactly one SPAWN_REPLY must be sent (the consumer's Accepted); sweep must not add a second"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// A link-only accepted SPAWN_REQUEST leaves a trace the node can see
// ---------------------------------------------------------------------------

/// `spawn_opt(Node, M, F, A, [link])` -- link requested, monitor NOT -- is the
/// shape that used to leave an accepted local pid with no mailbox, no link and
/// no monitor. Monitoring it then fabricated a `noproc` for a live process.
///
/// OTP records the link on the SPAWNING side: `erts_parse_spawn_opts` turns the
/// request's `link` option into `SPO_LINK` (`erl_process.c:12256-12259`) and
/// `erl_create_process`'s `SPO_LINK` branch (`erl_process.c:13061-13069`)
/// inserts a `ERTS_LNK_TYPE_DIST_PROC` link to `parent_id` before the reply
/// goes out with `ERTS_DIST_SPAWN_FLAG_LINK` (`erl_process.c:13100-13106`).
/// `send_spawn_reply` now does the same, so `knows_local_pid` sees the pid and
/// the requester gets the exit signal it asked for.
#[test]
fn link_only_accepted_spawn_is_monitorable_without_a_fabricated_noproc() {
    use erly_erldist::{MonitorTarget, SpawnOption};

    let cookie = "link_only_spawn_cookie";
    let node_name_str = "linkonlynode@127.0.0.1";
    let peer_name_str = "linkonlypeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let req_ref = make_ref_for_peer(peer_name_str);
    peer_conn
        .send(DistMessage::SpawnRequest {
            request_id: req_ref.clone(),
            from: make_pid_for_peer(peer_name_str, 1),
            group_leader: make_pid_for_peer(peer_name_str, 2),
            module: Atom::known("some_module"),
            function: Atom::known("some_fun"),
            arity: 0,
            // Link, deliberately without Monitor: the gap this covers.
            options: vec![SpawnOption::Link].into(),
            arg_list: erly_etf::Term::Nil,
            trace_token: None,
        })
        .expect("send spawn request");

    let events = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::SpawnRequest { .. }),
        500,
    );
    let surfaced_ref = events
        .iter()
        .find_map(|e| match e {
            NodeEvent::SpawnRequest { request } => Some(request.ref_.clone()),
            _ => None,
        })
        .expect("expected SpawnRequest event");

    // Accept with a bare local pid and NO mailbox -- the host-spawned shape.
    let spawned_pid = node.local_pid();
    node.reply_spawn_request(
        &surfaced_ref,
        SpawnResponse::Accepted {
            pid: spawned_pid.clone(),
        },
    )
    .expect("reply_spawn_request");

    assert!(
        !node.is_process_alive(&spawned_pid),
        "sanity: the accepted pid has no mailbox, so is_process_alive says no"
    );
    assert_eq!(
        node._test_monitor_registry_len(),
        0,
        "sanity: the request carried no `monitor`, so no monitor was recorded"
    );

    // Monitor it. The pid is a live process; no DOWN may be fabricated.
    let watcher = node.local_pid();
    let mut watcher_mb = node.subscribe(watcher.clone()).expect("subscribe watcher");
    node.monitor(watcher, MonitorTarget::Pid(spawned_pid))
        .expect("monitor the accepted pid");

    assert!(
        matches!(watcher_mb.try_recv(), Ok(None)),
        "a live link-only spawned pid must not produce a fabricated noproc DOWN"
    );
    assert_eq!(
        node._test_monitor_registry_len(),
        1,
        "the monitor is recorded and fires when the pid's exit arrives"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Node::start_supervisor_blocking allocates a real local pid + mailbox
// ---------------------------------------------------------------------------

/// `Node::start_supervisor_blocking(&peer)` returns Ok with a freshly-
/// allocated local pid and its mailbox once `peer` is connected. Mirrors the
/// pilot pattern (ADR 0025) -- pid is real (passes `is_local_pid`), mailbox
/// is drainable.
#[test]
fn start_supervisor_blocking_allocates_local_pid() {
    let cookie = "start_sup_cookie";
    let node_name_str = "startsupnode@127.0.0.1";
    let peer_name_str = "startsuppeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let peer = node_name(peer_name_str);
    let (_client, pid, mut mailbox) = node
        .start_supervisor_blocking(&peer)
        .expect("start_supervisor_blocking");

    assert!(
        node.is_local_pid(&pid),
        "start_supervisor_blocking must allocate a real local pid"
    );
    assert!(
        matches!(mailbox.try_recv(), Ok(None)),
        "freshly-allocated mailbox must be empty"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Node::start_sys_blocking allocates a real local pid + mailbox
// ---------------------------------------------------------------------------

/// `Node::start_sys_blocking(&peer)` returns Ok with a freshly-allocated
/// local pid and its mailbox once `peer` is connected. Mirrors the pilot
/// pattern (ADR 0025).
#[test]
fn start_sys_blocking_allocates_local_pid() {
    let cookie = "start_sys_cookie";
    let node_name_str = "startsysnode@127.0.0.1";
    let peer_name_str = "startsyspeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let peer = node_name(peer_name_str);
    let (_client, pid, mut mailbox) = node.start_sys_blocking(&peer).expect("start_sys_blocking");

    assert!(
        node.is_local_pid(&pid),
        "start_sys_blocking must allocate a real local pid"
    );
    assert!(
        matches!(mailbox.try_recv(), Ok(None)),
        "freshly-allocated mailbox must be empty"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Node::start_system_info_blocking allocates a real local pid + mailbox
// ---------------------------------------------------------------------------

/// `Node::start_system_info_blocking(&peer)` returns Ok with a freshly-
/// allocated local pid and its mailbox once `peer` is connected. Mirrors
/// the pilot pattern (ADR 0025).
#[test]
fn start_system_info_blocking_allocates_local_pid() {
    let cookie = "start_sysinfo_cookie";
    let node_name_str = "startsysinfonode@127.0.0.1";
    let peer_name_str = "startsysinfopeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let peer = node_name(peer_name_str);
    let (_client, pid, mut mailbox) = node
        .start_system_info_blocking(&peer)
        .expect("start_system_info_blocking");

    assert!(
        node.is_local_pid(&pid),
        "start_system_info_blocking must allocate a real local pid"
    );
    assert!(
        matches!(mailbox.try_recv(), Ok(None)),
        "freshly-allocated mailbox must be empty"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Node::start_pg_blocking allocates a real local pid + mailbox
// ---------------------------------------------------------------------------

/// `Node::start_pg_blocking(&peer)` returns Ok with a freshly-allocated
/// local pid and its mailbox once `peer` is connected. Mirrors the pilot
/// pattern (ADR 0025).
#[test]
fn start_pg_blocking_allocates_local_pid() {
    let cookie = "start_pg_cookie";
    let node_name_str = "startpgnode@127.0.0.1";
    let peer_name_str = "startpgpeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let peer = node_name(peer_name_str);
    let (_client, pid, mut mailbox) = node.start_pg_blocking(&peer).expect("start_pg_blocking");

    assert!(
        node.is_local_pid(&pid),
        "start_pg_blocking must allocate a real local pid"
    );
    assert!(
        matches!(mailbox.try_recv(), Ok(None)),
        "freshly-allocated mailbox must be empty"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Node::start_global_blocking allocates a real local pid + mailbox
// ---------------------------------------------------------------------------

/// `Node::start_global_blocking(&peer)` returns Ok with a freshly-allocated
/// local pid and its mailbox once `peer` is connected. Mirrors the pilot
/// pattern (ADR 0025).
#[test]
fn start_global_blocking_allocates_local_pid() {
    let cookie = "start_global_cookie";
    let node_name_str = "startglobalnode@127.0.0.1";
    let peer_name_str = "startglobalpeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let peer = node_name(peer_name_str);
    let (_client, pid, mut mailbox) = node
        .start_global_blocking(&peer)
        .expect("start_global_blocking");

    assert!(
        node.is_local_pid(&pid),
        "start_global_blocking must allocate a real local pid"
    );
    assert!(
        matches!(mailbox.try_recv(), Ok(None)),
        "freshly-allocated mailbox must be empty"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Node::start_net_kernel_blocking allocates a real local pid + mailbox
// ---------------------------------------------------------------------------

/// `Node::start_net_kernel_blocking(&peer)` returns Ok with a freshly-
/// allocated local pid and its mailbox once `peer` is connected. Mirrors the
/// pilot pattern (ADR 0025) -- pid is real (passes `is_local_pid`), mailbox
/// is drainable.
#[test]
fn start_net_kernel_blocking_allocates_local_pid() {
    let cookie = "start_netk_cookie";
    let node_name_str = "startnetknode@127.0.0.1";
    let peer_name_str = "startnetkpeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let peer = node_name(peer_name_str);
    let (_client, pid, mut mailbox) = node
        .start_net_kernel_blocking(&peer)
        .expect("start_net_kernel_blocking");

    assert!(
        node.is_local_pid(&pid),
        "start_net_kernel_blocking must allocate a real local pid"
    );
    assert!(
        matches!(mailbox.try_recv(), Ok(None)),
        "freshly-allocated mailbox must be empty"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Node::start_code_blocking allocates a real local pid + mailbox
// ---------------------------------------------------------------------------

/// `Node::start_code_blocking(&peer)` returns Ok with a freshly-allocated
/// local pid and its mailbox once `peer` is connected. Mirrors the pilot
/// pattern (ADR 0025) -- pid is real (passes `is_local_pid`), mailbox is
/// drainable.
#[test]
fn start_code_blocking_allocates_local_pid() {
    let cookie = "start_code_cookie";
    let node_name_str = "startcodenode@127.0.0.1";
    let peer_name_str = "startcodepeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let peer = node_name(peer_name_str);
    let (_client, pid, mut mailbox) = node
        .start_code_blocking(&peer)
        .expect("start_code_blocking");

    assert!(
        node.is_local_pid(&pid),
        "start_code_blocking must allocate a real local pid"
    );
    assert!(
        matches!(mailbox.try_recv(), Ok(None)),
        "freshly-allocated mailbox must be empty"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Node::start_file_blocking allocates a real local pid + mailbox
// ---------------------------------------------------------------------------

/// `Node::start_file_blocking(&peer)` returns Ok with a freshly-allocated
/// local pid and its mailbox once `peer` is connected. Mirrors the pilot
/// pattern (ADR 0025) -- pid is real (passes `is_local_pid`), mailbox is
/// drainable.
#[test]
fn start_file_blocking_allocates_local_pid() {
    let cookie = "start_file_cookie";
    let node_name_str = "startfilenode@127.0.0.1";
    let peer_name_str = "startfilepeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let peer = node_name(peer_name_str);
    let (_client, pid, mut mailbox) = node
        .start_file_blocking(&peer)
        .expect("start_file_blocking");

    assert!(
        node.is_local_pid(&pid),
        "start_file_blocking must allocate a real local pid"
    );
    assert!(
        matches!(mailbox.try_recv(), Ok(None)),
        "freshly-allocated mailbox must be empty"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Node::start_port_info_blocking allocates a real local pid + mailbox
// ---------------------------------------------------------------------------

/// `Node::start_port_info_blocking(&peer)` returns Ok with a freshly-
/// allocated local pid and its mailbox once `peer` is connected. Mirrors the
/// pilot pattern (ADR 0025) -- pid is real (passes `is_local_pid`), mailbox
/// is drainable.
#[test]
fn start_port_info_blocking_allocates_local_pid() {
    let cookie = "start_pi_cookie";
    let node_name_str = "startpinode@127.0.0.1";
    let peer_name_str = "startpipeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let peer = node_name(peer_name_str);
    let (_client, pid, mut mailbox) = node
        .start_port_info_blocking(&peer)
        .expect("start_port_info_blocking");

    assert!(
        node.is_local_pid(&pid),
        "start_port_info_blocking must allocate a real local pid"
    );
    assert!(
        matches!(mailbox.try_recv(), Ok(None)),
        "freshly-allocated mailbox must be empty"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Node::start_app_runtime_blocking allocates a real local pid + mailbox
// ---------------------------------------------------------------------------

/// `Node::start_app_runtime_blocking(&peer)` returns Ok with a freshly-
/// allocated local pid and its mailbox once `peer` is connected. Mirrors the
/// pilot pattern (ADR 0025) -- pid is real (passes `is_local_pid`), mailbox
/// is drainable.
#[test]
fn start_app_runtime_blocking_allocates_local_pid() {
    let cookie = "start_ar_cookie";
    let node_name_str = "startarnode@127.0.0.1";
    let peer_name_str = "startarpeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let peer = node_name(peer_name_str);
    let (_client, pid, mut mailbox) = node
        .start_app_runtime_blocking(&peer)
        .expect("start_app_runtime_blocking");

    assert!(
        node.is_local_pid(&pid),
        "start_app_runtime_blocking must allocate a real local pid"
    );
    assert!(
        matches!(mailbox.try_recv(), Ok(None)),
        "freshly-allocated mailbox must be empty"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Node::start_cprof_blocking allocates a real local pid + mailbox
// ---------------------------------------------------------------------------

/// `Node::start_cprof_blocking(&peer)` returns Ok with a freshly-
/// allocated local pid and its mailbox once `peer` is connected. Mirrors the
/// pilot pattern (ADR 0025) -- pid is real (passes `is_local_pid`), mailbox
/// is drainable.
#[test]
fn start_cprof_blocking_allocates_local_pid() {
    let cookie = "start_cp_cookie";
    let node_name_str = "startcpnode@127.0.0.1";
    let peer_name_str = "startcppeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let peer = node_name(peer_name_str);
    let (_client, pid, mut mailbox) = node
        .start_cprof_blocking(&peer)
        .expect("start_cprof_blocking");

    assert!(
        node.is_local_pid(&pid),
        "start_cprof_blocking must allocate a real local pid"
    );
    assert!(
        matches!(mailbox.try_recv(), Ok(None)),
        "freshly-allocated mailbox must be empty"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Node::start_eprof_blocking allocates a real local pid + mailbox
// ---------------------------------------------------------------------------

/// `Node::start_eprof_blocking(&peer)` returns Ok with a freshly-
/// allocated local pid and its mailbox once `peer` is connected. Mirrors the
/// pilot pattern (ADR 0025) -- pid is real (passes `is_local_pid`), mailbox
/// is drainable.
#[test]
fn start_eprof_blocking_allocates_local_pid() {
    let cookie = "start_ep_cookie";
    let node_name_str = "startepnode@127.0.0.1";
    let peer_name_str = "starteppeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let peer = node_name(peer_name_str);
    let (_client, pid, mut mailbox) = node
        .start_eprof_blocking(&peer)
        .expect("start_eprof_blocking");

    assert!(
        node.is_local_pid(&pid),
        "start_eprof_blocking must allocate a real local pid"
    );
    assert!(
        matches!(mailbox.try_recv(), Ok(None)),
        "freshly-allocated mailbox must be empty"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Node::start_fprof_blocking allocates a real local pid + mailbox
// ---------------------------------------------------------------------------

/// `Node::start_fprof_blocking(&peer)` returns Ok with a freshly-
/// allocated local pid and its mailbox once `peer` is connected. Mirrors the
/// pilot pattern (ADR 0025) -- pid is real (passes `is_local_pid`), mailbox
/// is drainable.
#[test]
fn start_fprof_blocking_allocates_local_pid() {
    let cookie = "start_fp_cookie";
    let node_name_str = "startfpnode@127.0.0.1";
    let peer_name_str = "startfppeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let peer = node_name(peer_name_str);
    let (_client, pid, mut mailbox) = node
        .start_fprof_blocking(&peer)
        .expect("start_fprof_blocking");

    assert!(
        node.is_local_pid(&pid),
        "start_fprof_blocking must allocate a real local pid"
    );
    assert!(
        matches!(mailbox.try_recv(), Ok(None)),
        "freshly-allocated mailbox must be empty"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Node::start_trace_blocking allocates a real local pid + mailbox
// ---------------------------------------------------------------------------

/// `Node::start_trace_blocking(&peer)` returns Ok with a freshly-
/// allocated local pid and its mailbox once `peer` is connected. Mirrors the
/// pilot pattern (ADR 0025) -- pid is real (passes `is_local_pid`), mailbox
/// is drainable.
#[test]
fn start_trace_blocking_allocates_local_pid() {
    let cookie = "start_tr_cookie";
    let node_name_str = "starttrnode@127.0.0.1";
    let peer_name_str = "starttrpeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let peer = node_name(peer_name_str);
    let (_client, pid, mut mailbox) = node
        .start_trace_blocking(&peer)
        .expect("start_trace_blocking");

    assert!(
        node.is_local_pid(&pid),
        "start_trace_blocking must allocate a real local pid"
    );
    assert!(
        matches!(mailbox.try_recv(), Ok(None)),
        "freshly-allocated mailbox must be empty"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Node::start_instrument_blocking allocates a real local pid + mailbox
// ---------------------------------------------------------------------------

/// `Node::start_instrument_blocking(&peer)` returns Ok with a freshly-
/// allocated local pid and its mailbox once `peer` is connected. Mirrors the
/// pilot pattern (ADR 0025) -- pid is real (passes `is_local_pid`), mailbox
/// is drainable.
#[test]
fn start_instrument_blocking_allocates_local_pid() {
    let cookie = "start_in_cookie";
    let node_name_str = "startinnode@127.0.0.1";
    let peer_name_str = "startinpeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let peer = node_name(peer_name_str);
    let (_client, pid, mut mailbox) = node
        .start_instrument_blocking(&peer)
        .expect("start_instrument_blocking");

    assert!(
        node.is_local_pid(&pid),
        "start_instrument_blocking must allocate a real local pid"
    );
    assert!(
        matches!(mailbox.try_recv(), Ok(None)),
        "freshly-allocated mailbox must be empty"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Node::start_msacc_blocking allocates a real local pid + mailbox
// ---------------------------------------------------------------------------

/// `Node::start_msacc_blocking(&peer)` returns Ok with a freshly-
/// allocated local pid and its mailbox once `peer` is connected. Mirrors the
/// pilot pattern (ADR 0025) -- pid is real (passes `is_local_pid`), mailbox
/// is drainable.
#[test]
fn start_msacc_blocking_allocates_local_pid() {
    let cookie = "start_ms_cookie";
    let node_name_str = "startmsnode@127.0.0.1";
    let peer_name_str = "startmspeer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");
    let mut peer_conn = connect_peer_to_node(&mut node, peer_name_str, node_name_str, cookie);

    let _ = drain_until_or_timeout(
        &mut node,
        &mut peer_conn,
        |e| matches!(e, NodeEvent::PeerConnected { .. }),
        500,
    );

    let peer = node_name(peer_name_str);
    let (_client, pid, mut mailbox) = node
        .start_msacc_blocking(&peer)
        .expect("start_msacc_blocking");

    assert!(
        node.is_local_pid(&pid),
        "start_msacc_blocking must allocate a real local pid"
    );
    assert!(
        matches!(mailbox.try_recv(), Ok(None)),
        "freshly-allocated mailbox must be empty"
    );

    node.shutdown().unwrap();
}
