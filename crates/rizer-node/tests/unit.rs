//! Unit tests for `rizer-node`.
//!
//! No I/O. No `#[ignore]`. These run in every `cargo test` invocation.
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

use std::net::SocketAddr;

use rizer_node::identity::ProcessRegistry;
use rizer_node::names::NamedProcessRegistry;
use rizer_node::{
    GlobalStrategy, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig, NodeError,
    NodeMode, SpawnResponse,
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
    "0.0.0.0:0".parse().unwrap()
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

// ---------------------------------------------------------------------------
// Node integration: composes registries
// ---------------------------------------------------------------------------

#[test]
fn node_for_test_composes_registries() {
    let mut node = Node::for_test(make_config(7)).expect("valid config");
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
}

#[test]
fn node_error_pid_not_local_carries_pid() {
    let pid = make_pid("remote@other.host", 99);
    let err = NodeError::PidNotLocal { pid: pid.clone() };
    match err {
        NodeError::PidNotLocal { pid: p } => assert_eq!(p, pid),
        other => panic!("unexpected variant: {other:?}"),
    }
}
