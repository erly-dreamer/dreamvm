//! Unit tests for the tokio `GlobalHost` bridge.
//!
//! These are a subset of the blocking sibling's surface tests, exercising
//! the same semantics over `erly-node-tokio` (via `Node::substrate().await`).
//! Three blocking-side scenarios are deferred here; see
//! `docs/crates/erly-global-host-tokio.md` ("Test strategy") for the list
//! and rationale. The cross-substrate behavioural coverage lives in
//! `erly-global-host-core` (it runs over `StubSubstrate`); the registry
//! behaviour over `erly-node-tokio` is covered here.
//!
//! Coverage:
//! - `register_name` + `whereis_name` round-trip (live local pid, atom name).
//! - `whereis_name` returns `None` for unknown / dead-local-pid names.
//! - `whereis_name` returns a remote pid without a liveness check.
//! - `register_name` returns `AlreadyRegistered` for a duplicate LIVE name.
//! - `register_name` overwrites a name whose local pid is dead
//!   (OTP `where/1` semantics).
//! - `unregister_name` removes the mapping and is idempotent (no error on
//!   unknown names), matching OTP.
//! - `registered_names` / `registered_count` return raw entries.
//! - `send` to a live local pid delivers the message.
//! - `send` returns `NotRegistered` for unknown names / dead local pids.
//! - dup-pid rejection by default; `with_node_allowing_multi_name` permits it.
//! - non-atom (tuple, integer) names round-trip through register/whereis.
//! - a registered holder's exit deletes its registration once the drive loop
//!   pumps the monitor down through `handle_mailbox_event`.
//! - only local registrations take a monitor, and `unregister_name` releases
//!   it (read through `Node::_test_monitor_registry_len`, which the stub
//!   substrate in `erly-global-host-core` cannot model).

use erly_etf::Term;
use erly_node_tokio::{MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node, NodeConfig};
use erly_symbols::{Atom, NodeName, Pid};

use erly_global_host_tokio::{GlobalHost, GlobalHostError};

fn atom_name(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn test_node() -> Node {
    Node::new(NodeConfig {
        name: NodeName::parse("globalhost_tokio_test@127.0.0.1").expect("valid name"),
        cookie: "test-cookie".to_owned(),
        creation: 1,
        ..NodeConfig::default()
    })
    .expect("node start")
}

fn unbounded_opts() -> MailboxOptions {
    MailboxOptions {
        policy: MailboxOverflowPolicy::Unbounded,
        trap_exit: false,
    }
}

#[tokio::test]
async fn register_and_whereis() {
    // whereis_name applies a liveness check (OTP global:where/1,
    // global.erl:2070-2082): a live local pid must have a subscribed mailbox.
    let node = test_node();
    let (pid, _mb) = node.spawn_local(unbounded_opts()).await;
    let mut global = GlobalHost::with_node(&node).await.expect("host spawns");
    let name = atom_name("my_service");
    global
        .register_name(&node, name.clone(), pid.clone())
        .await
        .expect("register");
    assert_eq!(global.whereis_name(&node, &name).await, Some(pid));
}

#[tokio::test]
async fn whereis_unknown_returns_none() {
    let node = test_node();
    let global = GlobalHost::with_node(&node).await.expect("host spawns");
    assert!(
        global
            .whereis_name(&node, &atom_name("no_such_name"))
            .await
            .is_none()
    );
}

#[tokio::test]
async fn whereis_returns_none_for_dead_local_pid() {
    // A name registered to a never-subscribed (dead) local pid must NOT be
    // returned by whereis_name -- OTP global:where/1 filters out dead local
    // pids via is_process_alive (global.erl:2070-2082).
    let node = test_node();
    let dead = node.local_pid().await; // allocated but never subscribed
    assert!(
        !node.is_process_alive(&dead).await,
        "sanity: an unsubscribed local pid is not alive"
    );
    let mut global = GlobalHost::with_node(&node).await.expect("host spawns");
    let name = atom_name("dead_service");
    global
        .register_name(&node, name.clone(), dead)
        .await
        .expect("register");
    // Registry holds the entry, but the pid is not alive.
    assert_eq!(global.registered_count(), 1);
    assert!(
        global.whereis_name(&node, &name).await.is_none(),
        "dead local pid must not be returned by whereis_name"
    );
}

#[tokio::test]
async fn whereis_returns_remote_pid_without_liveness_check() {
    // A remote pid is returned as-is: liveness is the owning node's
    // responsibility (OTP global:where/1, global.erl:2070-2082).
    let node = test_node();
    let mut global = GlobalHost::with_node(&node).await.expect("host spawns");
    let name = atom_name("remote_service");
    let remote = Pid::new(Atom::known("other@host"), 1, 0, 1);
    global
        .register_name(&node, name.clone(), remote.clone())
        .await
        .expect("register");
    assert_eq!(
        global.whereis_name(&node, &name).await,
        Some(remote),
        "remote pid must be returned without liveness check"
    );
}

#[tokio::test]
async fn register_duplicate_live_name_fails() {
    // OTP register_name/2 rejects a name registered to a LIVE pid; a name
    // whose local pid is dead reads as free (global.erl:454-466).
    let node = test_node();
    let (pid1, _mb) = node.spawn_local(unbounded_opts()).await;
    let mut global = GlobalHost::with_node(&node).await.expect("host spawns");
    let name = atom_name("dup_name");
    let pid2 = Pid::new(Atom::known("globalhost_tokio_test@127.0.0.1"), 99, 0, 1);
    global
        .register_name(&node, name.clone(), pid1)
        .await
        .expect("first register");
    let r = global.register_name(&node, name.clone(), pid2).await;
    assert!(matches!(r, Err(GlobalHostError::AlreadyRegistered { .. })));
}

#[tokio::test]
async fn register_overwrites_dead_local_pid() {
    // OTP `where(Name) =:= undefined` gates registration; a name whose local
    // pid is dead reads as undefined and re-registration is allowed without an
    // explicit unregister (global.erl:454-456, 2070-2082).
    let node = test_node();
    let mut global = GlobalHost::with_node(&node).await.expect("host spawns");
    let name = atom_name("phoenix");
    let dead = node.local_pid().await; // never subscribed -> dead
    global
        .register_name(&node, name.clone(), dead)
        .await
        .expect("register dead pid");
    let (live, _mb) = node.spawn_local(unbounded_opts()).await;
    global
        .register_name(&node, name.clone(), live.clone())
        .await
        .expect("re-register over dead pid must succeed");
    assert_eq!(global.whereis_name(&node, &name).await, Some(live));
}

#[tokio::test]
async fn unregister_removes_name() {
    let node = test_node();
    let (pid, _mb) = node.spawn_local(unbounded_opts()).await;
    let mut global = GlobalHost::with_node(&node).await.expect("host spawns");
    let name = atom_name("removable");
    global
        .register_name(&node, name.clone(), pid)
        .await
        .expect("register");
    global.unregister_name(&node, &name).await;
    assert!(global.whereis_name(&node, &name).await.is_none());
}

#[tokio::test]
async fn unregister_is_idempotent() {
    // OTP unregister_name/1 returns ok for unknown names (global.erl:484-500).
    let node = test_node();
    let mut global = GlobalHost::with_node(&node).await.expect("host spawns");
    global.unregister_name(&node, &atom_name("ghost")).await;
    global.unregister_name(&node, &atom_name("ghost")).await;
    assert_eq!(global.registered_count(), 0);
}

#[tokio::test]
async fn registered_names_and_count() {
    let node = test_node();
    let mut global = GlobalHost::with_node(&node).await.expect("host spawns");
    // Each name needs a distinct pid: OTP rejects the same pid under
    // multiple names by default (check_dupname).
    for (i, n) in ["alpha", "beta", "gamma"].iter().enumerate() {
        let pid = Pid::new(
            Atom::known("globalhost_tokio_test@127.0.0.1"),
            i as u32 + 1,
            0,
            1,
        );
        global
            .register_name(&node, atom_name(n), pid)
            .await
            .expect("register");
    }
    assert_eq!(global.registered_count(), 3);
    let mut got = global.registered_names();
    got.sort_by_key(|t| match t {
        Term::Atom(a) => a.as_str().to_string(),
        other => format!("{other:?}"),
    });
    let expected: Vec<Term> = ["alpha", "beta", "gamma"]
        .iter()
        .map(|n| atom_name(n))
        .collect();
    assert_eq!(got, expected);
}

#[tokio::test]
async fn send_to_local_pid_delivers_message() {
    let node = test_node();
    let (local_pid, mut mb) = node.spawn_local(unbounded_opts()).await;
    let mut global = GlobalHost::with_node(&node).await.expect("host spawns");
    let name = atom_name("receiver");
    global
        .register_name(&node, name.clone(), local_pid.clone())
        .await
        .expect("register");
    let recipient = global
        .send(&node, &name, Term::Atom(Atom::known("hello")))
        .await
        .expect("send");
    assert_eq!(
        recipient, local_pid,
        "send returns the recipient pid, as OTP global:send/2 does"
    );
    let event = mb.try_recv().expect("message present");
    assert!(matches!(event, Some(MailboxEvent::Message(Term::Atom(_)))));
}

#[tokio::test]
async fn send_to_unknown_name_fails() {
    let node = test_node();
    let global = GlobalHost::with_node(&node).await.expect("host spawns");
    let r = global.send(&node, &atom_name("missing"), Term::Nil).await;
    assert!(matches!(r, Err(GlobalHostError::NotRegistered { .. })));
}

#[tokio::test]
async fn send_to_dead_local_pid_fails() {
    // OTP send/2 calls whereis_name/1; a dead local pid reads as undefined
    // and send exits {badarg, ...} (global.erl:366-373). We surface NotRegistered.
    let node = test_node();
    let dead = node.local_pid().await;
    let mut global = GlobalHost::with_node(&node).await.expect("host spawns");
    let name = atom_name("ghost_receiver");
    global
        .register_name(&node, name.clone(), dead)
        .await
        .expect("register");
    let r = global
        .send(&node, &name, Term::Atom(Atom::known("hi")))
        .await;
    assert!(
        matches!(r, Err(GlobalHostError::NotRegistered { .. })),
        "send to a dead local pid must not silently route; got {r:?}"
    );
}

#[tokio::test]
async fn pid_already_registered_default() {
    // OTP default `global_multi_name_action = error`: registering one pid
    // under two names fails (global.erl:468-482, check_dupname).
    let node = test_node();
    let (pid, _mb) = node.spawn_local(unbounded_opts()).await;
    let mut global = GlobalHost::with_node(&node).await.expect("host spawns");
    global
        .register_name(&node, atom_name("first"), pid.clone())
        .await
        .expect("first");
    let r = global.register_name(&node, atom_name("second"), pid).await;
    assert!(matches!(
        r,
        Err(GlobalHostError::PidAlreadyRegistered { .. })
    ));
}

#[tokio::test]
async fn multi_name_allowed_with_opt_in() {
    // global_multi_name_action = allow (global.erl:468-482) permits one pid
    // under several names. new_allowing_multi_name opts in.
    let node = test_node();
    let (pid, _mb) = node.spawn_local(unbounded_opts()).await;
    let mut global = GlobalHost::with_node_allowing_multi_name(&node)
        .await
        .expect("host spawns");
    global
        .register_name(&node, atom_name("first"), pid.clone())
        .await
        .expect("first");
    global
        .register_name(&node, atom_name("second"), pid.clone())
        .await
        .expect("second name for same pid must succeed when allowed");
    assert_eq!(global.registered_count(), 2);
    assert_eq!(
        global.whereis_name(&node, &atom_name("first")).await,
        Some(pid.clone())
    );
    assert_eq!(
        global.whereis_name(&node, &atom_name("second")).await,
        Some(pid)
    );
}

#[tokio::test]
async fn tuple_name_round_trips() {
    // OTP names are term(); a tuple like {shard, 17} is a legal global name.
    let node = test_node();
    let (pid, _mb) = node.spawn_local(unbounded_opts()).await;
    let mut global = GlobalHost::with_node(&node).await.expect("host spawns");
    let name = Term::Tuple(vec![Term::Atom(Atom::known("shard")), Term::Integer(17)]);
    global
        .register_name(&node, name.clone(), pid.clone())
        .await
        .expect("register tuple name");
    assert_eq!(global.whereis_name(&node, &name).await, Some(pid));
}

#[tokio::test]
async fn integer_name_round_trips() {
    // A bare integer is also a legal global name.
    let node = test_node();
    let (pid, _mb) = node.spawn_local(unbounded_opts()).await;
    let mut global = GlobalHost::with_node(&node).await.expect("host spawns");
    let name = Term::Integer(42);
    global
        .register_name(&node, name.clone(), pid.clone())
        .await
        .expect("register integer name");
    assert_eq!(global.whereis_name(&node, &name).await, Some(pid));
}

// ---------------------------------------------------------------------------
// Monitor-based cleanup over the real tokio Node
// ---------------------------------------------------------------------------

/// The leak fix, end to end: a registered process that exits without calling
/// `unregister_name` frees its entry once the drive loop pumps its monitor
/// down through `handle_mailbox_event`. OTP does this from `global`'s DOWN
/// handler (`global.erl:1652-1656` -> `del_name/2`, `global.erl:2268-2279`).
#[tokio::test]
async fn holder_exit_deletes_the_registration() {
    let node = test_node();
    let mut global = GlobalHost::with_node(&node).await.expect("host spawns");

    let (pid, _mb) = node.spawn_local(unbounded_opts()).await;
    let name = atom_name("crasher");
    global
        .register_name(&node, name.clone(), pid.clone())
        .await
        .expect("register");
    assert_eq!(global.registered_count(), 1);

    node.exit(pid, Term::Atom(Atom::known("boom")))
        .await
        .expect("exit a live local pid");

    let mut pumped = 0usize;
    while let Ok(Some(event)) = global.mailbox().try_recv() {
        global.handle_mailbox_event(event);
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
        global.whereis_name(&node, &name).await.is_none(),
        "and the name resolves to nothing"
    );
}

/// `register_name` takes exactly one monitor per registration, remote pids
/// included -- OTP's `insert_global_name/6` monitors unconditionally
/// (`global.erl:2227`), and the node handles the cross-node half itself;
/// `unregister_name` releases it, as OTP's `delete_global_name2/4` does with
/// `erlang:demonitor(Ref, [flush])` (`global.erl:2298-2312`). Read through
/// the node's monitor registry, which the stub substrate in
/// `erly-global-host-core` cannot model.
///
/// The remote half cannot be read that way: this node has never connected to
/// `other@host`, and erly does not connect on demand, so `monitor` answers
/// `noconnection` on the spot and records no row -- a row for a peer that
/// never connected could never fire. What proves the monitor was taken is the
/// DOWN itself; nothing would arrive if `register_name` had skipped the
/// monitor for a remote holder. Mirrors the blocking sibling.
#[tokio::test]
async fn monitors_are_taken_and_released_with_the_registration() {
    let node = test_node();
    let mut global = GlobalHost::with_node(&node).await.expect("host spawns");
    assert_eq!(
        node._test_monitor_registry_len().await,
        0,
        "sanity: constructing the host takes no monitor"
    );

    let (local, _mb) = node.spawn_local(unbounded_opts()).await;
    let name = atom_name("local_svc");
    global
        .register_name(&node, name.clone(), local)
        .await
        .expect("register a local pid");
    assert_eq!(
        node._test_monitor_registry_len().await,
        1,
        "a local registration takes one monitor"
    );

    let remote = Pid::new(Atom::known("other@host"), 7, 0, 1);
    let remote_name = atom_name("remote_svc");
    global
        .register_name(&node, remote_name.clone(), remote)
        .await
        .expect("register a remote pid");
    assert_eq!(
        node._test_monitor_registry_len().await,
        1,
        "the remote registration strands no monitor row for a peer that never \
         connected"
    );

    let mut pumped = 0usize;
    while let Ok(Some(event)) = global.mailbox().try_recv() {
        global.handle_mailbox_event(event);
        pumped += 1;
    }
    assert!(
        pumped > 0,
        "a remote registration takes a monitor too -- the unreachable peer's \
         noconnection DOWN is the evidence"
    );
    assert!(
        global.whereis_name(&node, &remote_name).await.is_none(),
        "and the DOWN deleted the registration, as OTP's global does"
    );

    global.unregister_name(&node, &name).await;
    assert_eq!(
        node._test_monitor_registry_len().await,
        0,
        "unregister_name demonitored the local holder, the last one left"
    );
}
