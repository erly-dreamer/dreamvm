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
//! - dup-pid rejection by default; `new_allowing_multi_name` permits it.
//! - non-atom (tuple, integer) names round-trip through register/whereis.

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
    let mut global = GlobalHost::new();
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
    let global = GlobalHost::new();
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
    let mut global = GlobalHost::new();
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
    let mut global = GlobalHost::new();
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
    let mut global = GlobalHost::new();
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
    let mut global = GlobalHost::new();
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
    let mut global = GlobalHost::new();
    let name = atom_name("removable");
    global
        .register_name(&node, name.clone(), pid)
        .await
        .expect("register");
    global.unregister_name(&name);
    assert!(global.whereis_name(&node, &name).await.is_none());
}

#[tokio::test]
async fn unregister_is_idempotent() {
    // OTP unregister_name/1 returns ok for unknown names (global.erl:484-500).
    let mut global = GlobalHost::new();
    global.unregister_name(&atom_name("ghost"));
    global.unregister_name(&atom_name("ghost"));
    assert_eq!(global.registered_count(), 0);
}

#[tokio::test]
async fn registered_names_and_count() {
    let node = test_node();
    let mut global = GlobalHost::new();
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
    let mut global = GlobalHost::new();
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
    let global = GlobalHost::new();
    let r = global.send(&node, &atom_name("missing"), Term::Nil).await;
    assert!(matches!(r, Err(GlobalHostError::NotRegistered { .. })));
}

#[tokio::test]
async fn send_to_dead_local_pid_fails() {
    // OTP send/2 calls whereis_name/1; a dead local pid reads as undefined
    // and send exits {badarg, ...} (global.erl:366-373). We surface NotRegistered.
    let node = test_node();
    let dead = node.local_pid().await;
    let mut global = GlobalHost::new();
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
    let mut global = GlobalHost::new();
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
    let mut global = GlobalHost::new_allowing_multi_name();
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
    let mut global = GlobalHost::new();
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
    let mut global = GlobalHost::new();
    let name = Term::Integer(42);
    global
        .register_name(&node, name.clone(), pid.clone())
        .await
        .expect("register integer name");
    assert_eq!(global.whereis_name(&node, &name).await, Some(pid));
}

#[test]
fn default_yields_empty_host() {
    // `Default for GlobalHost` matches `GlobalHost::new()`: an empty
    // registry with multi-name disabled. Guards against a future
    // `derive(Default)` slip-up that would skip the `new()` invariants.
    let host = GlobalHost::default();
    assert_eq!(host.registered_count(), 0);
    assert!(host.registered_names().is_empty());
}
