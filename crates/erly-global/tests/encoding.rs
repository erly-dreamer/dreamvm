//! Unit tests for `global` BIF RPC envelope encoding.
//!
//! Verifies that each encoder produces the correct `(module, function, args)`
//! `RpcEnvelope`. Args lists are pattern-matched to confirm element shape.
//!
//! Per ADR 0017's test-allocation discipline, these tests are pure-function
//! sans-io; no `Adapter`, no `GlobalClient`. Lifecycle and real-OTP integration
//! tests live in `erly-global-blocking`.

use erly_etf::{Sign, Term};
use erly_global::{
    LockId, LockRetries, RpcEnvelope, encode_del_lock_call, encode_del_lock_nodes_call,
    encode_disconnect_call, encode_info_call, encode_re_register_name_call,
    encode_register_name_call, encode_registered_names_call, encode_set_lock_call,
    encode_set_lock_nodes_call, encode_set_lock_retries_call, encode_sync_call,
    encode_sync_nodes_call, encode_unregister_name_call, encode_whereis_name_call,
};
use erly_otp_harness::mock::{atom, atom_term};
use erly_symbols::{NodeName, Pid};

fn make_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 0, 0, 1)
}

fn extract_list_elements(t: &Term) -> &[Term] {
    match t {
        Term::List { elements, .. } => elements.as_slice(),
        Term::Nil => &[],
        _ => panic!("expected list, got {t:?}"),
    }
}

// ---------------------------------------------------------------------------
// registered_names
// ---------------------------------------------------------------------------

#[test]
fn registered_names_module_and_function() {
    let env = encode_registered_names_call();
    assert_eq!(env.module.as_str(), "global");
    assert_eq!(env.function.as_str(), "registered_names");
}

#[test]
fn registered_names_args_is_nil() {
    let env = encode_registered_names_call();
    assert_eq!(env.args, Term::Nil, "registered_names takes no arguments");
}

#[test]
fn registered_names_label() {
    let env = encode_registered_names_call();
    assert_eq!(env.label, "global:registered_names");
}

// ---------------------------------------------------------------------------
// whereis_name
// ---------------------------------------------------------------------------

#[test]
fn whereis_name_module_and_function() {
    let name = atom_term("my_name");
    let env = encode_whereis_name_call(name);
    assert_eq!(env.module.as_str(), "global");
    assert_eq!(env.function.as_str(), "whereis_name");
}

#[test]
fn whereis_name_args_is_list_with_name() {
    let name = atom_term("my_server");
    let env = encode_whereis_name_call(name.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "whereis_name takes 1 arg (name)");
    assert_eq!(elems[0], name);
}

#[test]
fn whereis_name_label() {
    let env = encode_whereis_name_call(atom_term("x"));
    assert_eq!(env.label, "global:whereis_name");
}

#[test]
fn whereis_name_with_atom_name() {
    let name = atom_term("my_global_process");
    let env = encode_whereis_name_call(name.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[0], name);
}

#[test]
fn whereis_name_with_tuple_name() {
    // Names are arbitrary terms; a tuple name should pass through unchanged.
    let name = Term::Tuple(vec![atom_term("shard"), Term::SmallInteger(17)]);
    let env = encode_whereis_name_call(name.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[0], name);
}

#[test]
fn whereis_name_with_integer_name() {
    // Names can be integers.
    let name = Term::SmallInteger(42);
    let env = encode_whereis_name_call(name.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[0], name);
}

// ---------------------------------------------------------------------------
// Distinct encoders: module/function differ, no aliasing
// ---------------------------------------------------------------------------

#[test]
fn registered_names_and_whereis_name_differ_in_function() {
    let reg_env = encode_registered_names_call();
    let where_env = encode_whereis_name_call(atom_term("x"));
    assert_eq!(reg_env.module.as_str(), where_env.module.as_str());
    assert_ne!(reg_env.function.as_str(), where_env.function.as_str());
}

// ---------------------------------------------------------------------------
// RpcEnvelope is Clone
// ---------------------------------------------------------------------------

#[test]
fn rpc_envelope_is_clone() {
    let env: RpcEnvelope = encode_registered_names_call();
    let _clone = env.clone();
}

#[test]
fn whereis_name_rpc_envelope_is_clone() {
    let env: RpcEnvelope = encode_whereis_name_call(atom_term("foo"));
    let _clone = env.clone();
}

// ---------------------------------------------------------------------------
// register_name
// ---------------------------------------------------------------------------

#[test]
fn register_name_module_and_function() {
    let env = encode_register_name_call(atom_term("my_name"), make_pid());
    assert_eq!(env.module.as_str(), "global");
    assert_eq!(env.function.as_str(), "register_name");
}

#[test]
fn register_name_args_is_list_with_name_and_pid() {
    let name = atom_term("my_server");
    let pid = make_pid();
    let env = encode_register_name_call(name.clone(), pid.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 2, "register_name takes 2 args (name, pid)");
    assert_eq!(elems[0], name);
    assert_eq!(elems[1], Term::Pid(pid));
}

#[test]
fn register_name_label() {
    let env = encode_register_name_call(atom_term("x"), make_pid());
    assert_eq!(env.label, "global:register_name");
}

// ---------------------------------------------------------------------------
// unregister_name
// ---------------------------------------------------------------------------

#[test]
fn unregister_name_module_and_function() {
    let env = encode_unregister_name_call(atom_term("my_name"));
    assert_eq!(env.module.as_str(), "global");
    assert_eq!(env.function.as_str(), "unregister_name");
}

#[test]
fn unregister_name_args_is_list_with_name() {
    let name = atom_term("my_server");
    let env = encode_unregister_name_call(name.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "unregister_name takes 1 arg (name)");
    assert_eq!(elems[0], name);
}

#[test]
fn unregister_name_label() {
    let env = encode_unregister_name_call(atom_term("x"));
    assert_eq!(env.label, "global:unregister_name");
}

// ---------------------------------------------------------------------------
// re_register_name
// ---------------------------------------------------------------------------

#[test]
fn re_register_name_module_and_function() {
    let env = encode_re_register_name_call(atom_term("my_name"), make_pid());
    assert_eq!(env.module.as_str(), "global");
    assert_eq!(env.function.as_str(), "re_register_name");
}

#[test]
fn re_register_name_args_is_list_with_name_and_pid() {
    let name = atom_term("my_server");
    let pid = make_pid();
    let env = encode_re_register_name_call(name.clone(), pid.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 2, "re_register_name takes 2 args (name, pid)");
    assert_eq!(elems[0], name);
    assert_eq!(elems[1], Term::Pid(pid));
}

#[test]
fn re_register_name_label() {
    let env = encode_re_register_name_call(atom_term("x"), make_pid());
    assert_eq!(env.label, "global:re_register_name");
}

// ---------------------------------------------------------------------------
// set_lock / del_lock
// ---------------------------------------------------------------------------

fn sample_lock_id() -> LockId {
    LockId::new(atom_term("my_resource"), atom_term("me"))
}

fn extract_tuple_elements(t: &Term) -> &[Term] {
    match t {
        Term::Tuple(elems) => elems.as_slice(),
        other => panic!("expected tuple, got {other:?}"),
    }
}

fn assert_lock_id_storage_moved(encode: impl FnOnce(LockId) -> RpcEnvelope) {
    let resource = vec![1, 2, 3];
    let requester = vec![4, 5, 6];
    let resource_ptr = resource.as_ptr();
    let requester_ptr = requester.as_ptr();
    let env = encode(LockId::new(Term::Binary(resource), Term::Binary(requester)));
    let args = extract_list_elements(&env.args);
    let id = extract_tuple_elements(&args[0]);
    let Term::Binary(resource) = &id[0] else {
        panic!("expected binary resource id");
    };
    let Term::Binary(requester) = &id[1] else {
        panic!("expected binary requester id");
    };
    assert_eq!(resource.as_ptr(), resource_ptr);
    assert_eq!(requester.as_ptr(), requester_ptr);
}

#[test]
fn set_lock_module_and_function() {
    let env = encode_set_lock_call(sample_lock_id());
    assert_eq!(env.module.as_str(), "global");
    assert_eq!(env.function.as_str(), "set_lock");
}

#[test]
fn set_lock_args_is_list_with_id_tuple() {
    let id = sample_lock_id();
    let env = encode_set_lock_call(id.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "set_lock/1 takes 1 arg (id)");
    let id_elems = extract_tuple_elements(&elems[0]);
    assert_eq!(id_elems.len(), 2);
    assert_eq!(id_elems[0], id.resource_id);
    assert_eq!(id_elems[1], id.requester_id);
}

#[test]
fn set_lock_label_is_arity_1() {
    let env = encode_set_lock_call(sample_lock_id());
    assert_eq!(env.label, "global:set_lock/1");
}

#[test]
fn set_lock_nodes_module_and_function() {
    let nodes = vec![NodeName::parse("peer@127.0.0.1").expect("valid node name")];
    let env = encode_set_lock_nodes_call(sample_lock_id(), nodes);
    assert_eq!(env.module.as_str(), "global");
    assert_eq!(env.function.as_str(), "set_lock");
}

#[test]
fn set_lock_nodes_args_is_list_with_id_and_node_list() {
    let id = sample_lock_id();
    let nodes = vec![
        NodeName::parse("peer1@127.0.0.1").expect("valid node name"),
        NodeName::parse("peer2@127.0.0.1").expect("valid node name"),
    ];
    let env = encode_set_lock_nodes_call(id, nodes);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 2, "set_lock/2 takes 2 args (id, nodes)");
    let node_elems = extract_list_elements(&elems[1]);
    assert_eq!(node_elems.len(), 2);
    assert_eq!(node_elems[0], atom_term("peer1@127.0.0.1"));
    assert_eq!(node_elems[1], atom_term("peer2@127.0.0.1"));
}

#[test]
fn set_lock_nodes_moves_canonical_node_atom_into_envelope() {
    // Use a >22-byte node name so `Atom` is `Shared(Arc<str>)` rather than
    // stack-inlined, letting `.as_ptr()` verify zero heap reallocation.
    let node = NodeName::parse("long_canonical_peer_node@127.0.0.1").expect("valid node name");
    let node_ptr = node.as_atom().as_str().as_ptr();

    let env = encode_set_lock_nodes_call(sample_lock_id(), vec![node]);
    let args = extract_list_elements(&env.args);
    let nodes = extract_list_elements(&args[1]);
    let Term::Atom(encoded) = &nodes[0] else {
        panic!("expected node atom");
    };

    assert_eq!(encoded.as_str().as_ptr(), node_ptr);
}

#[test]
fn set_lock_nodes_empty_list_is_nil() {
    let env = encode_set_lock_nodes_call(sample_lock_id(), vec![]);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[1], Term::Nil, "empty Nodes must encode as Nil");
}

#[test]
fn set_lock_nodes_label_is_arity_2() {
    let env = encode_set_lock_nodes_call(sample_lock_id(), vec![]);
    assert_eq!(env.label, "global:set_lock/2");
}

#[test]
fn set_lock_retries_encodes_id_nodes_and_zero_retries() {
    let id = sample_lock_id();
    let nodes = vec![NodeName::parse("peer@127.0.0.1").expect("valid node name")];
    let env = encode_set_lock_retries_call(id.clone(), nodes, LockRetries::Finite(0));

    assert_eq!(env.module.as_str(), "global");
    assert_eq!(env.function.as_str(), "set_lock");
    assert_eq!(env.label, "global:set_lock/3");

    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 3, "set_lock/3 takes id, nodes, retries");
    assert_eq!(
        extract_tuple_elements(&elems[0]),
        [id.resource_id, id.requester_id]
    );
    assert_eq!(
        extract_list_elements(&elems[1]),
        [atom_term("peer@127.0.0.1")]
    );
    assert_eq!(elems[2], Term::Integer(0));
}

#[test]
fn set_lock_retries_encodes_infinity_atom_and_empty_nodes() {
    let env = encode_set_lock_retries_call(sample_lock_id(), vec![], LockRetries::Infinity);
    let elems = extract_list_elements(&env.args);

    assert_eq!(elems[1], Term::Nil);
    assert_eq!(elems[2], atom_term("infinity"));
}

#[test]
fn set_lock_retries_encodes_finite_values_without_narrowing() {
    for count in [1, i32::MAX as u64] {
        let env =
            encode_set_lock_retries_call(sample_lock_id(), vec![], LockRetries::Finite(count));
        let elems = extract_list_elements(&env.args);
        assert_eq!(elems[2], Term::Integer(count as i32));
    }

    for count in [i32::MAX as u64 + 1, u64::MAX] {
        let env =
            encode_set_lock_retries_call(sample_lock_id(), vec![], LockRetries::Finite(count));
        let elems = extract_list_elements(&env.args);
        let Term::BigInt(bigint) = &elems[2] else {
            panic!(
                "expected bignum for retry count {count}, got {:?}",
                elems[2]
            );
        };
        assert_eq!(bigint.sign, Sign::Positive);
        let mut expected = count.to_le_bytes().to_vec();
        while expected.last() == Some(&0) {
            expected.pop();
        }
        assert_eq!(bigint.digits, expected);
    }
}

#[test]
fn del_lock_module_and_function() {
    let env = encode_del_lock_call(sample_lock_id());
    assert_eq!(env.module.as_str(), "global");
    assert_eq!(env.function.as_str(), "del_lock");
}

#[test]
fn del_lock_args_is_list_with_id_tuple() {
    let id = sample_lock_id();
    let env = encode_del_lock_call(id.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "del_lock/1 takes 1 arg (id)");
    let id_elems = extract_tuple_elements(&elems[0]);
    assert_eq!(id_elems[0], id.resource_id);
    assert_eq!(id_elems[1], id.requester_id);
}

#[test]
fn del_lock_label_is_arity_1() {
    let env = encode_del_lock_call(sample_lock_id());
    assert_eq!(env.label, "global:del_lock/1");
}

#[test]
fn del_lock_nodes_module_and_function() {
    let nodes = vec![NodeName::parse("peer@127.0.0.1").expect("valid node name")];
    let env = encode_del_lock_nodes_call(sample_lock_id(), nodes);
    assert_eq!(env.module.as_str(), "global");
    assert_eq!(env.function.as_str(), "del_lock");
}

#[test]
fn del_lock_nodes_args_is_list_with_id_and_node_list() {
    let id = sample_lock_id();
    let nodes = vec![NodeName::parse("peer@127.0.0.1").expect("valid node name")];
    let env = encode_del_lock_nodes_call(id, nodes);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 2, "del_lock/2 takes 2 args (id, nodes)");
    let node_elems = extract_list_elements(&elems[1]);
    assert_eq!(node_elems.len(), 1);
    assert_eq!(node_elems[0], atom_term("peer@127.0.0.1"));
}

#[test]
fn del_lock_nodes_label_is_arity_2() {
    let env = encode_del_lock_nodes_call(sample_lock_id(), vec![]);
    assert_eq!(env.label, "global:del_lock/2");
}

#[test]
fn lock_encoders_move_owned_id_term_storage() {
    assert_lock_id_storage_moved(encode_set_lock_call);
    assert_lock_id_storage_moved(|id| encode_set_lock_nodes_call(id, vec![]));
    assert_lock_id_storage_moved(|id| {
        encode_set_lock_retries_call(id, vec![], LockRetries::Finite(0))
    });
    assert_lock_id_storage_moved(encode_del_lock_call);
    assert_lock_id_storage_moved(|id| encode_del_lock_nodes_call(id, vec![]));
}

#[test]
fn register_name_rpc_envelope_is_clone() {
    let env: RpcEnvelope = encode_register_name_call(atom_term("x"), make_pid());
    let _clone = env.clone();
}

// ---------------------------------------------------------------------------
// sync, disconnect, and info
// ---------------------------------------------------------------------------

#[test]
fn sync_zero_arity_envelope() {
    let env = encode_sync_call();
    assert_eq!(env.module.as_str(), "global");
    assert_eq!(env.function.as_str(), "sync");
    assert_eq!(env.args, Term::Nil);
    assert_eq!(env.label, "global:sync/0");
}

#[test]
fn sync_nodes_encodes_non_empty_node_list() {
    let nodes = vec![
        NodeName::parse("a@127.0.0.1").expect("valid node name"),
        NodeName::parse("b@127.0.0.1").expect("valid node name"),
    ];
    let env = encode_sync_nodes_call(nodes);
    let args = extract_list_elements(&env.args);
    assert_eq!(args.len(), 1);
    assert_eq!(
        extract_list_elements(&args[0]),
        [atom_term("a@127.0.0.1"), atom_term("b@127.0.0.1")]
    );
    assert_eq!(env.label, "global:sync/1");
}

#[test]
fn sync_nodes_encodes_empty_node_list_as_nil_argument() {
    let env = encode_sync_nodes_call(vec![]);
    let args = extract_list_elements(&env.args);
    assert_eq!(args, [Term::Nil]);
}

#[test]
fn disconnect_zero_arity_envelope() {
    let env = encode_disconnect_call();
    assert_eq!(env.module.as_str(), "global");
    assert_eq!(env.function.as_str(), "disconnect");
    assert_eq!(env.args, Term::Nil);
    assert_eq!(env.label, "global:disconnect/0");
}

#[test]
fn info_zero_arity_envelope() {
    let env = encode_info_call();
    assert_eq!(env.module.as_str(), "global");
    assert_eq!(env.function.as_str(), "info");
    assert_eq!(env.args, Term::Nil);
    assert_eq!(env.label, "global:info/0");
}
