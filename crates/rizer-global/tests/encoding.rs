//! Unit tests for `global` BIF RPC envelope encoding.
//!
//! Verifies that each encoder produces the correct `(module, function, args)`
//! `RpcEnvelope`. Args lists are pattern-matched to confirm element shape.
//!
//! Per ADR 0017's test-allocation discipline, these tests are pure-function
//! sans-io; no `Adapter`, no `GlobalClient`. Lifecycle and real-OTP integration
//! tests live in `rizer-global-blocking`.

use rizer_etf::Term;
use rizer_global::{RpcEnvelope, encode_registered_names_call, encode_whereis_name_call};
use rizer_otp_harness::mock::atom_term;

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
