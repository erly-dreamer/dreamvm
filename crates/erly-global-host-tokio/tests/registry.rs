//! Unit tests for `GlobalHost` (tokio) name registry operations.
//!
//! Coverage:
//! - `register_name` adds a name-pid mapping.
//! - `whereis_name` returns the registered pid when it is alive.
//! - `whereis_name` returns `None` for unknown name.
//! - `whereis_name` returns `None` for a dead (never-subscribed) local pid.
//! - `register_name` returns `AlreadyRegistered` for a duplicate name.
//! - `unregister_name` removes the mapping.
//! - `unregister_name` returns `NotRegistered` for unknown name.
//! - `registered_names` and `registered_count` are correct.
//! - `send` to a local pid delivers the message.
//! - `send` returns `NotRegistered` for an unknown name.
//! - `Default` constructor works.

use erly_etf::Term;
use erly_node_tokio::{MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node, NodeConfig};
use erly_symbols::{Atom, NodeName, Pid};

use erly_global_host_tokio::GlobalHost;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn test_node() -> Node {
    Node::new(NodeConfig {
        name: NodeName::parse("globalhost_tokio_test@127.0.0.1").expect("valid name"),
        creation: 1,
        ..NodeConfig::default()
    })
    .expect("node start")
}

fn fake_pid() -> Pid {
    Pid::new(atom("globalhost_tokio_test@127.0.0.1"), 1, 0, 1)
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
    // global.erl:2070-2082): a live local pid must have a subscribed
    // mailbox. Spawn one so the lookup succeeds.
    let node = test_node();
    let (pid, _mb) = node.spawn_local(unbounded_opts()).await;
    let mut global = GlobalHost::new();
    let name = atom("svc");
    global.register_name(name.clone(), pid.clone()).unwrap();
    assert_eq!(global.whereis_name(&node, &name).await, Some(pid));
}

#[tokio::test]
async fn whereis_unknown_returns_none() {
    let node = test_node();
    let global = GlobalHost::new();
    assert!(global.whereis_name(&node, &atom("nothing")).await.is_none());
}

#[tokio::test]
async fn whereis_dead_local_pid_returns_none() {
    // A name registered to a never-subscribed (dead) local pid must NOT be
    // returned by whereis_name -- OTP global:where/1 filters out dead local
    // pids via is_process_alive. Pre-liveness-check this returned the dead
    // pid as if alive.
    let node = test_node();
    let dead = node.local_pid().await; // allocated but never subscribed
    assert!(
        !node.is_process_alive(&dead).await,
        "sanity: an unsubscribed local pid is not alive"
    );
    let mut global = GlobalHost::new();
    let name = atom("dead_svc");
    global.register_name(name.clone(), dead).unwrap();
    assert!(
        global.whereis_name(&node, &name).await.is_none(),
        "whereis_name must filter out a dead local pid"
    );
}

#[test]
fn register_duplicate_fails() {
    let mut global = GlobalHost::new();
    let name = atom("dup");
    global.register_name(name.clone(), fake_pid()).unwrap();
    let r = global.register_name(name.clone(), fake_pid());
    assert!(matches!(
        r,
        Err(erly_global_host_tokio::GlobalHostError::AlreadyRegistered { .. })
    ));
}

#[tokio::test]
async fn unregister_removes_name() {
    let node = test_node();
    let (pid, _mb) = node.spawn_local(unbounded_opts()).await;
    let mut global = GlobalHost::new();
    let name = atom("gone");
    global.register_name(name.clone(), pid).unwrap();
    global.unregister_name(&name).unwrap();
    assert!(global.whereis_name(&node, &name).await.is_none());
}

#[test]
fn unregister_unknown_fails() {
    let mut global = GlobalHost::new();
    let r = global.unregister_name(&atom("ghost"));
    assert!(matches!(
        r,
        Err(erly_global_host_tokio::GlobalHostError::NotRegistered { .. })
    ));
}

#[test]
fn registered_names_and_count() {
    let mut global = GlobalHost::new();
    let names = ["x", "y", "z"];
    for n in &names {
        global.register_name(atom(n), fake_pid()).unwrap();
    }
    assert_eq!(global.registered_count(), 3);
    let mut got = global.registered_names();
    got.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    let expected: Vec<Atom> = names.iter().map(|n| atom(n)).collect();
    assert_eq!(got, expected);
}

#[tokio::test]
async fn send_to_local_pid_delivers_message() {
    let node = test_node();
    let (local_pid, mut mb) = node
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;

    let mut global = GlobalHost::new();
    let name = atom("receiver");
    global.register_name(name.clone(), local_pid).unwrap();

    global
        .send(&node, &name, Term::Atom(atom("ping")))
        .await
        .unwrap();

    let event = mb.try_recv().expect("message present");
    assert!(matches!(event, Some(MailboxEvent::Message(Term::Atom(_)))));
}

#[tokio::test]
async fn send_to_unknown_name_fails() {
    let node = test_node();
    let global = GlobalHost::new();
    let r = global.send(&node, &atom("nope"), Term::Nil).await;
    assert!(matches!(
        r,
        Err(erly_global_host_tokio::GlobalHostError::NotRegistered { .. })
    ));
}

#[test]
fn default_constructor_works() {
    let _host = GlobalHost::default();
}
