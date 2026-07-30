//! Unit tests for `port_info` BIF RPC envelope encoding.
//!
//! Verifies that each encoder produces the correct `(module, function, args)`
//! `RpcEnvelope`. Per ADR 0017's test-allocation discipline, these tests are
//! pure-function sans-io; no `Adapter`, no live client.

use erly_etf::Term;
use erly_otp_harness::mock::atom;
use erly_port_info::{
    Item, RpcEnvelope, encode_port_info_call_all, encode_port_info_call_item, encode_ports_call,
};
use erly_symbols::Port;

fn make_port() -> Port {
    Port::new(atom("nonode@nohost"), 1, 1)
}

fn extract_list_elements(t: &Term) -> &[Term] {
    match t {
        Term::List { elements, .. } => elements.as_slice(),
        Term::Nil => &[],
        _ => panic!("expected list, got {t:?}"),
    }
}

// ---------------------------------------------------------------------------
// erlang:ports/0
// ---------------------------------------------------------------------------

#[test]
fn ports_module_and_function() {
    let env: RpcEnvelope = encode_ports_call();
    assert_eq!(env.module.as_str(), "erlang");
    assert_eq!(env.function.as_str(), "ports");
}

#[test]
fn ports_args_is_nil() {
    let env = encode_ports_call();
    assert_eq!(env.args, Term::Nil, "ports/0 takes no arguments");
}

#[test]
fn ports_label() {
    let env = encode_ports_call();
    assert_eq!(env.label, "erlang:ports");
}

// ---------------------------------------------------------------------------
// erlang:port_info/1
// ---------------------------------------------------------------------------

#[test]
fn port_info_all_module_and_function() {
    let port = make_port();
    let env = encode_port_info_call_all(&port);
    assert_eq!(env.module.as_str(), "erlang");
    assert_eq!(env.function.as_str(), "port_info");
}

#[test]
fn port_info_all_args_contains_port() {
    let port = make_port();
    let env = encode_port_info_call_all(&port);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "port_info/1 takes 1 arg (the port)");
    assert_eq!(elems[0], Term::Port(port));
}

#[test]
fn port_info_all_label() {
    let port = make_port();
    let env = encode_port_info_call_all(&port);
    assert_eq!(env.label, "erlang:port_info/1");
}

// ---------------------------------------------------------------------------
// erlang:port_info/2
// ---------------------------------------------------------------------------

#[test]
fn port_info_item_module_and_function() {
    let port = make_port();
    let env = encode_port_info_call_item(port, &Item::Id);
    assert_eq!(env.module.as_str(), "erlang");
    assert_eq!(env.function.as_str(), "port_info");
}

#[test]
fn port_info_item_args_contains_port_and_item() {
    let port = make_port();
    let env = encode_port_info_call_item(port.clone(), &Item::Id);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 2, "port_info/2 takes 2 args");
    assert_eq!(elems[0], Term::Port(port));
    assert!(
        matches!(&elems[1], Term::Atom(a) if a.as_str() == "id"),
        "second arg should be atom `id`, got {:?}",
        elems[1]
    );
}

#[test]
fn port_info_item_label() {
    let port = make_port();
    let env = encode_port_info_call_item(port, &Item::Connected);
    assert_eq!(env.label, "erlang:port_info/2");
}

/// Each `Item` variant encodes as its documented wire atom.
#[test]
fn item_wire_atoms() {
    let expected: &[(&Item, &str)] = &[
        (&Item::Connected, "connected"),
        (&Item::Id, "id"),
        (&Item::Input, "input"),
        (&Item::Links, "links"),
        (&Item::Locking, "locking"),
        (&Item::Memory, "memory"),
        (&Item::Monitors, "monitors"),
        (&Item::MonitoredBy, "monitored_by"),
        (&Item::Name, "name"),
        (&Item::OsPid, "os_pid"),
        (&Item::Output, "output"),
        (&Item::Parallelism, "parallelism"),
        (&Item::QueueSize, "queue_size"),
        (&Item::RegisteredName, "registered_name"),
    ];
    let port = make_port();
    for (item, expected_atom) in expected {
        let env = encode_port_info_call_item(port.clone(), item);
        let elems = extract_list_elements(&env.args);
        assert!(
            matches!(&elems[1], Term::Atom(a) if a.as_str() == *expected_atom),
            "item {expected_atom}: expected atom `{expected_atom}`, got {:?}",
            elems[1]
        );
    }
}

/// `encode_port_info_call_all` and `encode_port_info_call_item` differ only
/// in arg count and label, not module/function.
#[test]
fn all_and_item_same_module_and_function() {
    let port = make_port();
    let all = encode_port_info_call_all(&port);
    let item_call = encode_port_info_call_item(port, &Item::Id);
    assert_eq!(all.module.as_str(), item_call.module.as_str());
    assert_eq!(all.function.as_str(), item_call.function.as_str());
    assert_ne!(all.label, item_call.label, "labels must differ");
}

/// `RpcEnvelope` is `Clone`.
#[test]
fn rpc_envelope_is_clone() {
    let env: RpcEnvelope = encode_ports_call();
    let _clone = env.clone();
}
