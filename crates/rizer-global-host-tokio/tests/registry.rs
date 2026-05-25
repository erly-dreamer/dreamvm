//! Unit tests for `GlobalHost` (tokio) name registry operations.
//!
//! Coverage:
//! - `register_name` adds a name-pid mapping.
//! - `whereis_name` returns the registered pid.
//! - `whereis_name` returns `None` for unknown name.
//! - `register_name` returns `AlreadyRegistered` for a duplicate name.
//! - `unregister_name` removes the mapping.
//! - `unregister_name` returns `NotRegistered` for unknown name.
//! - `registered_names` and `registered_count` are correct.
//! - `send` to a local pid delivers the message.
//! - `send` returns `NotRegistered` for an unknown name.
//! - `Default` constructor works.

use rizer_etf::Term;
use rizer_node_tokio::{MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node, NodeConfig};
use rizer_symbols::{Atom, NodeName, Pid};

use rizer_global_host_tokio::GlobalHost;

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

#[test]
fn register_and_whereis() {
    let mut global = GlobalHost::new();
    let name = atom("svc");
    let pid = fake_pid();
    global.register_name(name.clone(), pid.clone()).unwrap();
    assert_eq!(global.whereis_name(&name), Some(&pid));
}

#[test]
fn whereis_unknown_returns_none() {
    let global = GlobalHost::new();
    assert!(global.whereis_name(&atom("nothing")).is_none());
}

#[test]
fn register_duplicate_fails() {
    let mut global = GlobalHost::new();
    let name = atom("dup");
    global.register_name(name.clone(), fake_pid()).unwrap();
    let r = global.register_name(name.clone(), fake_pid());
    assert!(matches!(
        r,
        Err(rizer_global_host_tokio::GlobalHostError::AlreadyRegistered { .. })
    ));
}

#[test]
fn unregister_removes_name() {
    let mut global = GlobalHost::new();
    let name = atom("gone");
    global.register_name(name.clone(), fake_pid()).unwrap();
    global.unregister_name(&name).unwrap();
    assert!(global.whereis_name(&name).is_none());
}

#[test]
fn unregister_unknown_fails() {
    let mut global = GlobalHost::new();
    let r = global.unregister_name(&atom("ghost"));
    assert!(matches!(
        r,
        Err(rizer_global_host_tokio::GlobalHostError::NotRegistered { .. })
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
        Err(rizer_global_host_tokio::GlobalHostError::NotRegistered { .. })
    ));
}

#[test]
fn default_constructor_works() {
    let _host = GlobalHost::default();
}
