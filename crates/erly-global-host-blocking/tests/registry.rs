//! Unit tests for `GlobalHost` name registry operations.
//!
//! Tests verify register/unregister/whereis/send semantics and error cases.
//!
//! All tests use `Node::start_no_epmd` so no port binding occurs.
//!
//! Coverage:
//! - `register_name` adds a name-pid mapping.
//! - `whereis_name` returns a live registered local pid (subscribed mailbox).
//! - `whereis_name` returns None for a dead local pid (unsubscribed).
//! - `whereis_name` returns a remote pid without a liveness check.
//! - `whereis_name` returns `None` for unknown name.
//! - `register_name` returns `AlreadyRegistered` for a duplicate name.
//! - `unregister_name` removes the mapping.
//! - `unregister_name` returns `NotRegistered` for unknown name.
//! - `registered_names` returns all names.
//! - `registered_count` returns the correct count.
//! - `send` to a local pid delivers the message.
//! - `send` returns `NotRegistered` for an unknown name.
//! - `send` routes stale-creation pids (same node name, different creation)
//!   via RemotePid, confirmed via `Node::is_local_pid`.

use std::net::SocketAddr;
use std::time::Duration;

use erly_etf::Term;
use erly_node_blocking::{
    GlobalStrategy, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig, NodeMode,
};
use erly_symbols::{Atom, NodeName, Pid};

use erly_global_host_blocking::GlobalHost;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn test_node_config() -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("globalhost_test@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
        creation: 1,
        epmd: erly_epmd_blocking::ConnectOptions::default(),
        spawn_handler: None,
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: None,
    }
}

fn test_node() -> Node {
    Node::start_no_epmd(test_node_config()).expect("node starts")
}

fn fake_pid() -> Pid {
    Pid::new(atom("globalhost_test@127.0.0.1"), 1, 0, 1)
}

#[test]
fn register_and_whereis() {
    let mut node = test_node();

    // Use a real subscribed local pid so the liveness check passes.
    let pid = node.local_pid();
    let _mb = node.subscribe(pid.clone()).expect("subscribe");

    let mut global = GlobalHost::with_node(&mut node).expect("host start");
    let name = atom("my_service");

    global
        .register_name(name.clone(), pid.clone())
        .expect("register");

    let found = global.whereis_name(&node, &name);
    assert_eq!(found, Some(pid));
}

#[test]
fn whereis_unknown_returns_none() {
    let mut node = test_node();
    let global = GlobalHost::with_node(&mut node).expect("host start");

    let result = global.whereis_name(&node, &atom("no_such_name"));
    assert!(result.is_none());
}

#[test]
fn register_duplicate_fails() {
    let mut node = test_node();
    let mut global = GlobalHost::with_node(&mut node).expect("host start");

    let name = atom("dup_name");
    let pid1 = fake_pid();
    let pid2 = fake_pid();

    global
        .register_name(name.clone(), pid1)
        .expect("first register");
    let result = global.register_name(name.clone(), pid2);
    assert!(matches!(
        result,
        Err(erly_global_host_blocking::GlobalHostError::AlreadyRegistered { .. })
    ));
}

#[test]
fn unregister_removes_name() {
    let mut node = test_node();
    let mut global = GlobalHost::with_node(&mut node).expect("host start");

    let name = atom("removable");
    let pid = fake_pid();

    global.register_name(name.clone(), pid).expect("register");
    global.unregister_name(&name).expect("unregister");
    assert!(global.whereis_name(&node, &name).is_none());
}

#[test]
fn unregister_unknown_fails() {
    let mut node = test_node();
    let mut global = GlobalHost::with_node(&mut node).expect("host start");

    let result = global.unregister_name(&atom("ghost"));
    assert!(matches!(
        result,
        Err(erly_global_host_blocking::GlobalHostError::NotRegistered { .. })
    ));
}

#[test]
fn registered_names_and_count() {
    let mut node = test_node();
    let mut global = GlobalHost::with_node(&mut node).expect("host start");

    let names = ["alpha", "beta", "gamma"];
    for (i, n) in names.iter().enumerate() {
        // Each name needs a distinct pid -- OTP rejects the same pid
        // registered under multiple names (check_dupname).
        let pid = Pid::new(atom("globalhost_test@127.0.0.1"), i as u32 + 1, 0, 1);
        global.register_name(atom(n), pid).expect("register");
    }

    assert_eq!(global.registered_count(), 3);
    let mut got = global.registered_names();
    got.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    let expected: Vec<Atom> = names.iter().map(|n| atom(n)).collect();
    assert_eq!(got, expected);
}

#[test]
fn send_to_local_pid_delivers_message() {
    let mut node = test_node();

    // Subscribe a real local pid so send can deliver.
    let local_pid = node.local_pid();
    let mut mb = node.subscribe(local_pid.clone()).expect("subscribe");

    let mut global = GlobalHost::with_node(&mut node).expect("host start");
    let name = atom("receiver");
    global
        .register_name(name.clone(), local_pid.clone())
        .expect("register");

    global
        .send(&mut node, &name, Term::Atom(atom("hello")))
        .expect("send");

    let event = mb.try_recv().expect("recv ok").expect("message present");
    assert!(matches!(
        event,
        erly_node_blocking::MailboxEvent::Message(Term::Atom(_))
    ));
}

#[test]
fn send_to_unknown_name_fails() {
    let mut node = test_node();
    let global = GlobalHost::with_node(&mut node).expect("host start");

    let result = global.send(&mut node, &atom("missing"), Term::Nil);
    assert!(matches!(
        result,
        Err(erly_global_host_blocking::GlobalHostError::NotRegistered { .. })
    ));
}

#[test]
fn register_same_pid_under_second_name_fails_with_pid_already_registered() {
    // OTP global:register_name/2 rejects a pid already registered under a
    // different name (check_dupname, global.erl:452-482). Registering pid
    // under name `a` then again under name `b` must return
    // PidAlreadyRegistered carrying the existing name `a`.
    let mut node = test_node();
    let mut global = GlobalHost::with_node(&mut node).expect("host start");

    let name_a = atom("service_a");
    let name_b = atom("service_b");
    let pid = fake_pid();

    global
        .register_name(name_a.clone(), pid.clone())
        .expect("first register");

    let result = global.register_name(name_b, pid.clone());
    match result {
        Err(erly_global_host_blocking::GlobalHostError::PidAlreadyRegistered {
            pid: got_pid,
            name: got_name,
        }) => {
            assert_eq!(got_pid, pid);
            assert_eq!(got_name, name_a);
        }
        other => panic!("expected PidAlreadyRegistered, got {other:?}"),
    }
}

#[test]
fn register_two_different_pids_under_different_names_succeeds() {
    // Two distinct pids may each hold one name simultaneously.
    let mut node = test_node();
    let mut global = GlobalHost::with_node(&mut node).expect("host start");

    let pid1 = Pid::new(atom("globalhost_test@127.0.0.1"), 1, 0, 1);
    let pid2 = Pid::new(atom("globalhost_test@127.0.0.1"), 2, 0, 1);

    global
        .register_name(atom("name_one"), pid1)
        .expect("first register");
    global
        .register_name(atom("name_two"), pid2)
        .expect("second register");

    assert_eq!(global.registered_count(), 2);
}

// ---------------------------------------------------------------------------
// whereis_name liveness check (F-0001)
// ---------------------------------------------------------------------------

#[test]
fn whereis_name_returns_none_for_dead_local_pid() {
    // A local pid that was never subscribed (no mailbox) reads as dead.
    // whereis_name must return None even though the registry entry exists.
    // OTP global:where/1 calls is_process_alive for local pids and returns
    // undefined for dead ones (global.erl:2070-2082).
    let mut node = test_node();
    let mut global = GlobalHost::with_node(&mut node).expect("host start");

    let name = atom("dead_service");
    // Allocate but do NOT subscribe: the pid has no mailbox.
    let pid = node.local_pid();
    global.register_name(name.clone(), pid).expect("register");

    // Registry holds the entry, but the pid is not alive.
    assert_eq!(global.registered_count(), 1);
    assert!(
        global.whereis_name(&node, &name).is_none(),
        "dead local pid must not be returned by whereis_name"
    );
}

#[test]
fn whereis_name_returns_pid_after_subscribe() {
    // Subscribing the mailbox makes the pid alive; whereis_name returns it.
    let mut node = test_node();
    let pid = node.local_pid();
    let _mb = node.subscribe(pid.clone()).expect("subscribe");

    let mut global = GlobalHost::with_node(&mut node).expect("host start");
    let name = atom("live_service");
    global
        .register_name(name.clone(), pid.clone())
        .expect("register");

    let found = global.whereis_name(&node, &name);
    assert_eq!(found, Some(pid), "live local pid must be returned");
}

#[test]
fn whereis_name_returns_remote_pid_without_liveness_check() {
    // A remote pid is returned as-is: liveness is the owning node's
    // responsibility (OTP global:where/1, global.erl:2070-2082).
    let mut node = test_node();
    let mut global = GlobalHost::with_node(&mut node).expect("host start");

    let name = atom("remote_service");
    let remote = Pid::new(atom("other@host"), 1, 0, 1);
    global
        .register_name(name.clone(), remote.clone())
        .expect("register");

    let found = global.whereis_name(&node, &name);
    assert_eq!(
        found,
        Some(remote),
        "remote pid must be returned without liveness check"
    );
}

// ---------------------------------------------------------------------------
// send creation-aware routing (F-0003)
// ---------------------------------------------------------------------------

#[test]
fn send_distinguishes_same_name_different_creation_as_remote() {
    // A pid carrying this node's name but a different creation is NOT local
    // (node was restarted; same name@host, new incarnation). send must use
    // Node::is_local_pid (creation-aware), not a bare node-name string compare.
    //
    // We cannot drive the full remote-send path without a live peer, so we
    // assert the routing decision: Node::is_local_pid returns false for a
    // stale-creation pid, confirming that send would route it via RemotePid.
    let mut node = test_node();
    let pid = node.local_pid();
    // Same node name, different creation: a "previous incarnation" pid.
    let stale = Pid::new(pid.node().clone(), pid.id(), pid.serial(), 99);
    assert!(
        !node.is_local_pid(&stale),
        "stale-creation pid must not be considered local"
    );
    // A genuinely local subscribed pid is local.
    let _mb = node.subscribe(pid.clone()).expect("subscribe");
    assert!(node.is_local_pid(&pid), "current-creation pid is local");
}
