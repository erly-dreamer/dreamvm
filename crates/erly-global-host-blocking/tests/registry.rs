//! Unit tests for `GlobalHost` name registry operations.
//!
//! Tests verify register/unregister/whereis/send semantics and error cases.
//!
//! All tests use `Node::start_no_epmd` so no port binding occurs.
//!
//! Coverage:
//! - `register_name` adds a name-pid mapping (atom, tuple, integer names).
//! - `whereis_name` returns a live registered local pid (subscribed mailbox).
//! - `whereis_name` returns None for a dead local pid (unsubscribed).
//! - `whereis_name` returns a remote pid without a liveness check.
//! - `whereis_name` returns `None` for unknown name.
//! - `register_name` returns `AlreadyRegistered` for a duplicate LIVE name.
//! - `register_name` allows overwrite when the existing local pid is dead.
//! - `unregister_name` removes the mapping.
//! - `unregister_name` is idempotent for unknown names (a no-op).
//! - `registered_names` returns all names.
//! - `registered_count` returns the correct count.
//! - `send` to a local pid delivers the message.
//! - `send` returns `NotRegistered` for an unknown name.
//! - `send` returns `NotRegistered` for a dead local pid.
//! - `send` routes stale-creation pids (same node name, different creation)
//!   via RemotePid, confirmed via the substrate's `is_local_pid`.
//! - dup-pid rejection by default;
//!   `with_substrate_allowing_multi_name` permits it.
//! - non-atom (tuple, integer) names round-trip through register/whereis.
//! - a registered holder's exit deletes its registration once the drive loop
//!   pumps the monitor down through `handle_mailbox_event`.
//! - only local registrations take a monitor; `unregister_name` and the
//!   overwrite path release it (read through
//!   `Node::_test_monitor_registry_len`, which the stub substrate in
//!   `erly-global-host-core` cannot model).

use std::net::SocketAddr;
use std::time::Duration;

use erly_etf::Term;
use erly_node_blocking::{
    GlobalStrategy, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig, NodeMode,
};
use erly_symbols::{Atom, NodeName, Pid};

use erly_global_host_blocking::{GlobalHost, handle_mailbox_event};

/// Wrap an atom as an Erlang term name (the common case).
fn atom_name(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn test_node_config() -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("globalhost_test@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
        creation: 1,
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

fn test_node() -> Node {
    Node::start_no_epmd(test_node_config()).expect("node starts")
}

#[test]
fn register_and_whereis() {
    let mut node = test_node();

    // Use a real subscribed local pid so the liveness check passes.
    let pid = node.local_pid();
    let _mb = node.subscribe(pid.clone()).expect("subscribe");

    let mut global = GlobalHost::with_substrate(&mut node).expect("host spawns");
    let name = atom_name("my_service");

    global
        .register_name(&mut node, name.clone(), pid.clone())
        .expect("register");

    let found = global.whereis_name(&node, &name);
    assert_eq!(found, Some(pid));
}

#[test]
fn whereis_unknown_returns_none() {
    let mut node = test_node();
    let global = GlobalHost::with_substrate(&mut node).expect("host spawns");

    let result = global.whereis_name(&node, &atom_name("no_such_name"));
    assert!(result.is_none());
}

#[test]
fn register_duplicate_live_name_fails() {
    let mut node = test_node();

    // The first registration is to a LIVE local pid, so the name is taken.
    let pid1 = node.local_pid();
    let _mb = node.subscribe(pid1.clone()).expect("subscribe");

    let mut global = GlobalHost::with_substrate(&mut node).expect("host spawns");

    let name = atom_name("dup_name");
    let pid2 = Pid::new(Atom::known("globalhost_test@127.0.0.1"), 2, 0, 1);

    global
        .register_name(&mut node, name.clone(), pid1)
        .expect("first register");
    let result = global.register_name(&mut node, name.clone(), pid2);
    assert!(matches!(
        result,
        Err(erly_global_host_blocking::GlobalHostError::AlreadyRegistered { .. })
    ));
}

#[test]
fn unregister_removes_name() {
    let mut node = test_node();
    let pid = node.local_pid();
    let _mb = node.subscribe(pid.clone()).expect("subscribe");

    let mut global = GlobalHost::with_substrate(&mut node).expect("host spawns");

    let name = atom_name("removable");

    global
        .register_name(&mut node, name.clone(), pid)
        .expect("register");
    global.unregister_name(&mut node, &name);
    assert!(global.whereis_name(&node, &name).is_none());
}

#[test]
fn registered_names_and_count() {
    let mut node = test_node();
    let mut global = GlobalHost::with_substrate(&mut node).expect("host spawns");

    let names = ["alpha", "beta", "gamma"];
    for (i, n) in names.iter().enumerate() {
        // Each name needs a distinct pid -- OTP rejects the same pid
        // registered under multiple names (check_dupname).
        let pid = Pid::new(Atom::known("globalhost_test@127.0.0.1"), i as u32 + 1, 0, 1);
        global
            .register_name(&mut node, atom_name(n), pid)
            .expect("register");
    }

    assert_eq!(global.registered_count(), 3);
    let mut got = global.registered_names();
    got.sort_by_key(|t| match t {
        Term::Atom(a) => a.as_str().to_string(),
        other => format!("{other:?}"),
    });
    let expected: Vec<Term> = names.iter().map(|n| atom_name(n)).collect();
    assert_eq!(got, expected);
}

#[test]
fn send_to_local_pid_delivers_message() {
    let mut node = test_node();

    // Subscribe a real local pid so send can deliver.
    let local_pid = node.local_pid();
    let mut mb = node.subscribe(local_pid.clone()).expect("subscribe");

    let mut global = GlobalHost::with_substrate(&mut node).expect("host spawns");
    let name = atom_name("receiver");
    global
        .register_name(&mut node, name.clone(), local_pid.clone())
        .expect("register");

    let recipient = global
        .send(&mut node, &name, Term::Atom(Atom::known("hello")))
        .expect("send");
    assert_eq!(
        recipient, local_pid,
        "send returns the recipient pid, as OTP global:send/2 does"
    );

    let event = mb.try_recv().expect("recv ok").expect("message present");
    assert!(matches!(
        event,
        erly_node_blocking::MailboxEvent::Message(Term::Atom(_))
    ));
}

#[test]
fn send_to_unknown_name_fails() {
    let mut node = test_node();
    let global = GlobalHost::with_substrate(&mut node).expect("host spawns");

    let result = global.send(&mut node, &atom_name("missing"), Term::Nil);
    assert!(matches!(
        result,
        Err(erly_global_host_blocking::GlobalHostError::NotRegistered { .. })
    ));
}

#[test]
fn register_same_pid_under_second_name_fails_with_pid_already_registered() {
    // OTP global:register_name/2 rejects a pid already registered under a
    // different name by default (check_dupname, global.erl:468-482). Registering
    // pid under name `a` then again under name `b` must return
    // PidAlreadyRegistered carrying the existing name `a`.
    let mut node = test_node();

    let pid = node.local_pid();
    let _mb = node.subscribe(pid.clone()).expect("subscribe");

    let mut global = GlobalHost::with_substrate(&mut node).expect("host spawns");

    let name_a = atom_name("service_a");
    let name_b = atom_name("service_b");

    global
        .register_name(&mut node, name_a.clone(), pid.clone())
        .expect("first register");

    let result = global.register_name(&mut node, name_b, pid.clone());
    match result {
        Err(erly_global_host_blocking::GlobalHostError::PidAlreadyRegistered {
            pid: got_pid,
            existing_name: got_name,
        }) => {
            assert_eq!(got_pid, pid);
            assert_eq!(*got_name, name_a);
        }
        other => panic!("expected PidAlreadyRegistered, got {other:?}"),
    }
}

#[test]
fn register_two_different_pids_under_different_names_succeeds() {
    // Two distinct pids may each hold one name simultaneously.
    let mut node = test_node();
    let mut global = GlobalHost::with_substrate(&mut node).expect("host spawns");

    let pid1 = Pid::new(Atom::known("globalhost_test@127.0.0.1"), 1, 0, 1);
    let pid2 = Pid::new(Atom::known("globalhost_test@127.0.0.1"), 2, 0, 1);

    global
        .register_name(&mut node, atom_name("name_one"), pid1)
        .expect("first register");
    global
        .register_name(&mut node, atom_name("name_two"), pid2)
        .expect("second register");

    assert_eq!(global.registered_count(), 2);
}

// ---------------------------------------------------------------------------
// whereis_name liveness check
// ---------------------------------------------------------------------------

#[test]
fn whereis_name_returns_none_for_dead_local_pid() {
    // A local pid that was never subscribed (no mailbox) reads as dead.
    // whereis_name must return None even though the registry entry exists.
    // OTP global:where/1 calls is_process_alive for local pids and returns
    // undefined for dead ones (global.erl:2070-2082).
    let mut node = test_node();
    let mut global = GlobalHost::with_substrate(&mut node).expect("host spawns");

    let name = atom_name("dead_service");
    // Allocate but do NOT subscribe: the pid has no mailbox.
    let pid = node.local_pid();
    global
        .register_name(&mut node, name.clone(), pid)
        .expect("register");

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

    let mut global = GlobalHost::with_substrate(&mut node).expect("host spawns");
    let name = atom_name("live_service");
    global
        .register_name(&mut node, name.clone(), pid.clone())
        .expect("register");

    let found = global.whereis_name(&node, &name);
    assert_eq!(found, Some(pid), "live local pid must be returned");
}

#[test]
fn whereis_name_returns_remote_pid_without_liveness_check() {
    // A remote pid is returned as-is: liveness is the owning node's
    // responsibility (OTP global:where/1, global.erl:2070-2082).
    let mut node = test_node();
    let mut global = GlobalHost::with_substrate(&mut node).expect("host spawns");

    let name = atom_name("remote_service");
    let remote = Pid::new(Atom::known("other@host"), 1, 0, 1);
    global
        .register_name(&mut node, name.clone(), remote.clone())
        .expect("register");

    let found = global.whereis_name(&node, &name);
    assert_eq!(
        found,
        Some(remote),
        "remote pid must be returned without liveness check"
    );
}

// ---------------------------------------------------------------------------
// send creation-aware routing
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

// ---------------------------------------------------------------------------
// F-0001: register after death frees the name slot
// ---------------------------------------------------------------------------

#[test]
fn register_name_overwrites_dead_local_pid() {
    // OTP register_name gates on `where(Name) =:= undefined`; a name whose
    // local pid is dead reads as undefined, so the name is free for
    // re-registration without an explicit unregister (global.erl:454-456,
    // 2070-2082). A dead pid that never gets unregistered must NOT leak its
    // name slot forever.
    let mut node = test_node();
    let mut global = GlobalHost::with_substrate(&mut node).expect("host spawns");

    let name = atom_name("phoenix");

    // First registration to a local pid that is NOT subscribed -> dead.
    let dead = node.local_pid();
    global
        .register_name(&mut node, name.clone(), dead.clone())
        .expect("first register to dead pid");

    // A live pid can now claim the same name (overwrite the stale entry).
    let live = node.local_pid();
    let _mb = node.subscribe(live.clone()).expect("subscribe");
    global
        .register_name(&mut node, name.clone(), live.clone())
        .expect("re-register over a dead pid must succeed");

    assert_eq!(
        global.whereis_name(&node, &name),
        Some(live),
        "the name now resolves to the live pid"
    );
}

// ---------------------------------------------------------------------------
// F-0002: send to a dead local pid is an error
// ---------------------------------------------------------------------------

#[test]
fn send_to_dead_local_pid_fails() {
    // OTP send/2 calls whereis_name/1; a dead local pid reads as undefined and
    // send exits with {badarg, ...} rather than dropping the message
    // (global.erl:366-373). We surface NotRegistered.
    let mut node = test_node();
    let mut global = GlobalHost::with_substrate(&mut node).expect("host spawns");

    let name = atom_name("ghost_receiver");
    // Register an unsubscribed (dead) local pid.
    let dead = node.local_pid();
    global
        .register_name(&mut node, name.clone(), dead)
        .expect("register");

    let result = global.send(&mut node, &name, Term::Atom(Atom::known("hi")));
    assert!(
        matches!(
            result,
            Err(erly_global_host_blocking::GlobalHostError::NotRegistered { .. })
        ),
        "send to a dead local pid must not silently route; got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// F-0003: arbitrary term() names round-trip
// ---------------------------------------------------------------------------

#[test]
fn tuple_name_round_trips() {
    // OTP names are term(); a tuple like {shard, 17} is a legal global name.
    let mut node = test_node();
    let pid = node.local_pid();
    let _mb = node.subscribe(pid.clone()).expect("subscribe");

    let mut global = GlobalHost::with_substrate(&mut node).expect("host spawns");

    let name = Term::Tuple(vec![Term::Atom(Atom::known("shard")), Term::Integer(17)]);
    global
        .register_name(&mut node, name.clone(), pid.clone())
        .expect("register tuple name");

    assert_eq!(global.whereis_name(&node, &name), Some(pid));
}

#[test]
fn integer_name_round_trips() {
    // A bare integer is also a legal global name.
    let mut node = test_node();
    let pid = node.local_pid();
    let _mb = node.subscribe(pid.clone()).expect("subscribe");

    let mut global = GlobalHost::with_substrate(&mut node).expect("host spawns");

    let name = Term::Integer(42);
    global
        .register_name(&mut node, name.clone(), pid.clone())
        .expect("register integer name");

    assert_eq!(global.whereis_name(&node, &name), Some(pid));
}

#[test]
fn distinct_term_names_do_not_collide() {
    // {shard, 17} and {shard, 18} are distinct keys; the integer 17 is a third.
    let mut node = test_node();
    let mut global = GlobalHost::with_substrate(&mut node).expect("host spawns");

    let n1 = Term::Tuple(vec![Term::Atom(Atom::known("shard")), Term::Integer(17)]);
    let n2 = Term::Tuple(vec![Term::Atom(Atom::known("shard")), Term::Integer(18)]);
    let n3 = Term::Integer(17);

    let p1 = Pid::new(Atom::known("globalhost_test@127.0.0.1"), 1, 0, 1);
    let p2 = Pid::new(Atom::known("globalhost_test@127.0.0.1"), 2, 0, 1);
    let p3 = Pid::new(Atom::known("globalhost_test@127.0.0.1"), 3, 0, 1);

    global.register_name(&mut node, n1, p1).expect("n1");
    global.register_name(&mut node, n2, p2).expect("n2");
    global.register_name(&mut node, n3, p3).expect("n3");

    assert_eq!(global.registered_count(), 3);
}

// ---------------------------------------------------------------------------
// F-0005: multi-name opt-in
// ---------------------------------------------------------------------------

#[test]
fn multi_name_allowed_with_opt_in_constructor() {
    // OTP global_multi_name_action = allow permits one pid under several names
    // (check_dupname, global.erl:468-482). new_allowing_multi_name opts in.
    let mut node = test_node();
    let pid = node.local_pid();
    let _mb = node.subscribe(pid.clone()).expect("subscribe");

    let mut global =
        GlobalHost::with_substrate_allowing_multi_name(&mut node).expect("host spawns");

    global
        .register_name(&mut node, atom_name("first"), pid.clone())
        .expect("first name");
    global
        .register_name(&mut node, atom_name("second"), pid.clone())
        .expect("second name for same pid must succeed when allowed");

    assert_eq!(global.registered_count(), 2);
    assert_eq!(
        global.whereis_name(&node, &atom_name("first")),
        Some(pid.clone())
    );
    assert_eq!(global.whereis_name(&node, &atom_name("second")), Some(pid));
}

#[test]
fn multi_name_rejected_by_default() {
    // The default constructor matches OTP default (error): a pid cannot hold
    // a second name.
    let mut node = test_node();
    let pid = node.local_pid();
    let _mb = node.subscribe(pid.clone()).expect("subscribe");

    let mut global = GlobalHost::with_substrate(&mut node).expect("host spawns");

    global
        .register_name(&mut node, atom_name("first"), pid.clone())
        .expect("first name");
    let result = global.register_name(&mut node, atom_name("second"), pid);
    assert!(matches!(
        result,
        Err(erly_global_host_blocking::GlobalHostError::PidAlreadyRegistered { .. })
    ));
}

// ---------------------------------------------------------------------------
// F-0006: unregister is idempotent
// ---------------------------------------------------------------------------

#[test]
fn unregister_unknown_name_is_ok() {
    // OTP unregister_name/1 returns ok for unknown names (global.erl:484-500);
    // the crate is idempotent to match -- unregistering an unknown name is a
    // no-op that leaves the registry untouched.
    let mut node = test_node();
    let mut global = GlobalHost::with_substrate(&mut node).expect("host spawns");

    global.unregister_name(&mut node, &atom_name("ghost"));
    assert_eq!(global.registered_count(), 0);
}

#[test]
fn unregister_is_idempotent_after_registration() {
    let mut node = test_node();
    let pid = node.local_pid();
    let _mb = node.subscribe(pid.clone()).expect("subscribe");

    let mut global = GlobalHost::with_substrate(&mut node).expect("host spawns");
    let name = atom_name("twice");

    global
        .register_name(&mut node, name.clone(), pid)
        .expect("register");
    global.unregister_name(&mut node, &name);
    // Second unregister is a no-op (idempotent), not a panic.
    global.unregister_name(&mut node, &name);
    assert!(global.whereis_name(&node, &name).is_none());
}

// ---------------------------------------------------------------------------
// Monitor-based cleanup over the real blocking Node
// ---------------------------------------------------------------------------

/// The leak fix, end to end on a real node: a registered process that exits
/// without calling `unregister_name` frees its entry once the drive loop
/// pumps its monitor down. OTP does this from `global`'s DOWN handler
/// (`global.erl:1652-1656` -> `del_name/2`, `global.erl:2268-2279`).
#[test]
fn holder_exit_deletes_the_registration() {
    let mut node = test_node();
    let mut global = GlobalHost::with_substrate(&mut node).expect("host spawns");

    let pid = node.local_pid();
    let _mb = node.subscribe(pid.clone()).expect("subscribe");

    let name = atom_name("crasher");
    global
        .register_name(&mut node, name.clone(), pid.clone())
        .expect("register");
    assert_eq!(global.registered_count(), 1);

    // The holder dies without unregistering.
    node.exit(pid, Term::Atom(Atom::known("boom")))
        .expect("exit a live local pid");

    let mut pumped = 0usize;
    while let Ok(Some(event)) = global.mailbox().try_recv() {
        handle_mailbox_event(&mut global, event);
        pumped += 1;
    }
    assert!(
        pumped > 0,
        "the host's mailbox must carry the holder's monitor down"
    );

    assert_eq!(
        global.registered_count(),
        0,
        "the DOWN deleted the entry; registered_count no longer reports it"
    );
    assert!(
        global.whereis_name(&node, &name).is_none(),
        "and the name resolves to nothing"
    );
}

/// `register_name` takes exactly one monitor per registration, remote pids
/// included: OTP's `insert_global_name/6` monitors unconditionally
/// (`global.erl:2227`), and the node handles the cross-node half itself
/// (`MONITOR_P` out, the peer's `MONITOR_P_EXIT` or a synthesised
/// `noconnection` back).
///
/// The local half is read through the node's monitor registry, which the stub
/// substrate cannot model. The remote half cannot be: this node has never
/// connected to `other@host`, and erly does not connect on demand, so
/// `monitor` answers `noconnection` on the spot and records no row -- a row
/// for a peer that never connected could never fire. What proves the monitor
/// was taken is the DOWN itself: register the remote pid, pump the host's
/// mailbox, and the registration is gone. Nothing would arrive if
/// `register_name` had skipped the monitor for a remote holder.
#[test]
fn every_registration_takes_a_monitor() {
    let mut node = test_node();
    let mut global = GlobalHost::with_substrate(&mut node).expect("host spawns");
    assert_eq!(
        node._test_monitor_registry_len(),
        0,
        "sanity: constructing the host takes no monitor"
    );

    let local = node.local_pid();
    let _mb = node.subscribe(local.clone()).expect("subscribe");
    global
        .register_name(&mut node, atom_name("local_svc"), local)
        .expect("register a local pid");
    assert_eq!(
        node._test_monitor_registry_len(),
        1,
        "a local registration takes one monitor"
    );

    let remote = Pid::new(Atom::known("other@host"), 7, 0, 1);
    let remote_name = atom_name("remote_svc");
    global
        .register_name(&mut node, remote_name.clone(), remote)
        .expect("register a remote pid");
    assert_eq!(
        global.registered_count(),
        2,
        "the remote registration is recorded"
    );
    assert_eq!(
        node._test_monitor_registry_len(),
        1,
        "and strands no monitor row for a peer that never connected"
    );

    let mut pumped = 0usize;
    while let Ok(Some(event)) = global.mailbox().try_recv() {
        handle_mailbox_event(&mut global, event);
        pumped += 1;
    }
    assert!(
        pumped > 0,
        "a remote registration takes a monitor too -- the unreachable peer's \
         noconnection DOWN is the evidence"
    );
    assert!(
        global.whereis_name(&node, &remote_name).is_none(),
        "and the DOWN deleted the registration, as OTP's global does"
    );
    assert_eq!(
        node._test_monitor_registry_len(),
        1,
        "the local holder's monitor is untouched"
    );
}

/// `unregister_name` releases the monitor, not just the registry row. OTP's
/// `delete_global_name2/4` calls `erlang:demonitor(Ref, [flush])` before
/// dropping the ETS rows (`global.erl:2298-2312`); without the release, a
/// long-lived host leaks a node-side monitor entry per registration churn --
/// the same unbounded growth the entry deletion fixes, one layer down.
#[test]
fn unregister_name_releases_the_monitor() {
    let mut node = test_node();
    let mut global = GlobalHost::with_substrate(&mut node).expect("host spawns");

    let pid = node.local_pid();
    let _mb = node.subscribe(pid.clone()).expect("subscribe");

    let name = atom_name("transient");
    global
        .register_name(&mut node, name.clone(), pid)
        .expect("register");
    assert_eq!(node._test_monitor_registry_len(), 1);

    global.unregister_name(&mut node, &name);
    assert_eq!(
        node._test_monitor_registry_len(),
        0,
        "unregister_name demonitored the holder"
    );
}

/// Overwriting a name whose local holder died releases the stale monitor and
/// takes a fresh one, rather than accumulating both.
///
/// The dead holder's monitor never reaches the registry at all: `Node::monitor`
/// answers a dead local pid with an immediate `noproc` DOWN and records
/// nothing (OTP `bif.c`'s `monitor` BIF). The registry-length assertions here
/// pin both halves -- nothing stranded by the dead registration, exactly one
/// entry after the live one.
#[test]
fn overwrite_releases_the_stale_monitor() {
    let mut node = test_node();
    let mut global = GlobalHost::with_substrate(&mut node).expect("host spawns");

    let name = atom_name("phoenix");
    let dead = node.local_pid(); // never subscribed -> dead
    global
        .register_name(&mut node, name.clone(), dead)
        .expect("register the dead pid");
    assert_eq!(
        node._test_monitor_registry_len(),
        0,
        "a dead pid's monitor fires noproc immediately and strands no entry"
    );

    let live = node.local_pid();
    let _mb = node.subscribe(live.clone()).expect("subscribe");
    global
        .register_name(&mut node, name.clone(), live.clone())
        .expect("overwrite the stale entry");

    assert_eq!(
        node._test_monitor_registry_len(),
        1,
        "the stale monitor was released and exactly one fresh monitor taken"
    );
    assert_eq!(global.whereis_name(&node, &name), Some(live));
}
