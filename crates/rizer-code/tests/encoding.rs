//! Unit tests for `code` BIF RPC envelope encoding.
//!
//! Verifies that each encoder produces the correct `(module, function, args)`
//! `RpcEnvelope`. Per ADR 0017's test-allocation discipline, these tests are
//! pure-function sans-io; no `Adapter`, no live client.

use rizer_code::{
    RpcEnvelope, encode_all_loaded_call, encode_get_mode_call, encode_get_path_call,
    encode_module_status_all_call, encode_module_status_call, encode_module_status_list_call,
    encode_purge_call, encode_soft_purge_call, encode_which_call,
};
use rizer_etf::Term;
use rizer_otp_harness::mock::atom;

fn make_atom(s: &str) -> rizer_symbols::Atom {
    atom(s)
}

fn extract_list_elements(t: &Term) -> &[Term] {
    match t {
        Term::List { elements, .. } => elements.as_slice(),
        Term::Nil => &[],
        _ => panic!("expected list, got {t:?}"),
    }
}

// ---------------------------------------------------------------------------
// code:all_loaded/0
// ---------------------------------------------------------------------------

#[test]
fn all_loaded_module_and_function() {
    let env: RpcEnvelope = encode_all_loaded_call();
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "all_loaded");
}

#[test]
fn all_loaded_args_is_nil() {
    let env = encode_all_loaded_call();
    assert_eq!(env.args, Term::Nil, "all_loaded/0 takes no arguments");
}

#[test]
fn all_loaded_label() {
    let env = encode_all_loaded_call();
    assert_eq!(env.label, "code:all_loaded");
}

// ---------------------------------------------------------------------------
// code:which/1
// ---------------------------------------------------------------------------

#[test]
fn which_module_and_function() {
    let m = make_atom("kernel");
    let env = encode_which_call(&m);
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "which");
}

#[test]
fn which_args_contains_module_atom() {
    let m = make_atom("kernel");
    let env = encode_which_call(&m);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "which/1 takes 1 arg (the module)");
    assert!(
        matches!(&elems[0], Term::Atom(a) if a.as_str() == "kernel"),
        "first arg should be atom `kernel`, got {:?}",
        elems[0]
    );
}

#[test]
fn which_label() {
    let m = make_atom("kernel");
    let env = encode_which_call(&m);
    assert_eq!(env.label, "code:which");
}

// ---------------------------------------------------------------------------
// code:module_status/1
// ---------------------------------------------------------------------------

#[test]
fn module_status_module_and_function() {
    let m = make_atom("kernel");
    let env = encode_module_status_call(&m);
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "module_status");
}

#[test]
fn module_status_args_contains_module_atom() {
    let m = make_atom("stdlib");
    let env = encode_module_status_call(&m);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "module_status/1 takes 1 arg");
    assert!(
        matches!(&elems[0], Term::Atom(a) if a.as_str() == "stdlib"),
        "first arg should be atom `stdlib`, got {:?}",
        elems[0]
    );
}

#[test]
fn module_status_label() {
    let m = make_atom("stdlib");
    let env = encode_module_status_call(&m);
    assert_eq!(env.label, "code:module_status");
}

// ---------------------------------------------------------------------------
// code:purge/1
// ---------------------------------------------------------------------------

#[test]
fn purge_module_and_function() {
    let m = make_atom("mymod");
    let env = encode_purge_call(&m);
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "purge");
}

#[test]
fn purge_args_contains_module_atom() {
    let m = make_atom("mymod");
    let env = encode_purge_call(&m);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "purge/1 takes 1 arg");
    assert!(
        matches!(&elems[0], Term::Atom(a) if a.as_str() == "mymod"),
        "first arg should be atom `mymod`, got {:?}",
        elems[0]
    );
}

#[test]
fn purge_label() {
    let m = make_atom("mymod");
    let env = encode_purge_call(&m);
    assert_eq!(env.label, "code:purge");
}

// ---------------------------------------------------------------------------
// code:soft_purge/1
// ---------------------------------------------------------------------------

#[test]
fn soft_purge_module_and_function() {
    let m = make_atom("mymod");
    let env = encode_soft_purge_call(&m);
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "soft_purge");
}

#[test]
fn soft_purge_args_contains_module_atom() {
    let m = make_atom("mymod");
    let env = encode_soft_purge_call(&m);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "soft_purge/1 takes 1 arg");
    assert!(
        matches!(&elems[0], Term::Atom(a) if a.as_str() == "mymod"),
        "first arg should be atom `mymod`, got {:?}",
        elems[0]
    );
}

#[test]
fn soft_purge_label() {
    let m = make_atom("mymod");
    let env = encode_soft_purge_call(&m);
    assert_eq!(env.label, "code:soft_purge");
}

// ---------------------------------------------------------------------------
// code:module_status/1 (list form)
// ---------------------------------------------------------------------------

#[test]
fn module_status_list_module_and_function() {
    let modules = [make_atom("kernel"), make_atom("stdlib"), make_atom("myapp")];
    let env = encode_module_status_list_call(&modules);
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "module_status");
}

#[test]
fn module_status_list_args_wraps_module_list() {
    let modules = [make_atom("kernel"), make_atom("stdlib"), make_atom("myapp")];
    let env = encode_module_status_list_call(&modules);
    // args is [Modules] -- the outer list contains the single argument (the module list).
    let outer = extract_list_elements(&env.args);
    assert_eq!(
        outer.len(),
        1,
        "module_status/1 list form passes one argument"
    );
    // The inner element is the proper list of atoms.
    let inner = extract_list_elements(&outer[0]);
    assert_eq!(inner.len(), 3, "inner list has one entry per module");
    assert!(
        matches!(&inner[0], Term::Atom(a) if a.as_str() == "kernel"),
        "first module: {:?}",
        inner[0]
    );
    assert!(
        matches!(&inner[1], Term::Atom(a) if a.as_str() == "stdlib"),
        "second module: {:?}",
        inner[1]
    );
    assert!(
        matches!(&inner[2], Term::Atom(a) if a.as_str() == "myapp"),
        "third module: {:?}",
        inner[2]
    );
}

#[test]
fn module_status_list_label() {
    let modules = [make_atom("kernel")];
    let env = encode_module_status_list_call(&modules);
    assert_eq!(env.label, "code:module_status/1[list]");
}

#[test]
fn module_status_list_empty_slice_encodes_nil_inner_list() {
    let env = encode_module_status_list_call(&[]);
    // args = [[]] = [Nil]; the outer arg-list has one element which is Nil.
    let outer = extract_list_elements(&env.args);
    assert_eq!(outer.len(), 1);
    assert_eq!(outer[0], Term::Nil, "empty module list encodes as Nil");
}

// ---------------------------------------------------------------------------
// code:module_status/0 (no-arg form)
// ---------------------------------------------------------------------------

#[test]
fn module_status_all_module_and_function() {
    let env = encode_module_status_all_call();
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "module_status");
}

#[test]
fn module_status_all_args_is_nil() {
    let env = encode_module_status_all_call();
    assert_eq!(env.args, Term::Nil, "module_status/0 takes no arguments");
}

#[test]
fn module_status_all_label() {
    let env = encode_module_status_all_call();
    assert_eq!(env.label, "code:module_status/0");
}

// ---------------------------------------------------------------------------
// code:get_path/0
// ---------------------------------------------------------------------------

#[test]
fn get_path_module_and_function() {
    let env = encode_get_path_call();
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "get_path");
}

#[test]
fn get_path_args_is_nil() {
    let env = encode_get_path_call();
    assert_eq!(env.args, Term::Nil, "get_path/0 takes no arguments");
}

#[test]
fn get_path_label() {
    let env = encode_get_path_call();
    assert_eq!(env.label, "code:get_path");
}

// ---------------------------------------------------------------------------
// code:get_mode/0
// ---------------------------------------------------------------------------

#[test]
fn get_mode_module_and_function() {
    let env = encode_get_mode_call();
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "get_mode");
}

#[test]
fn get_mode_args_is_nil() {
    let env = encode_get_mode_call();
    assert_eq!(env.args, Term::Nil, "get_mode/0 takes no arguments");
}

#[test]
fn get_mode_label() {
    let env = encode_get_mode_call();
    assert_eq!(env.label, "code:get_mode");
}

// ---------------------------------------------------------------------------
// Structural: all one-arg callers use the same module "code"
// ---------------------------------------------------------------------------

#[test]
fn all_callers_target_code_module() {
    let m = make_atom("kernel");
    let envs = [
        encode_which_call(&m),
        encode_module_status_call(&m),
        encode_purge_call(&m),
        encode_soft_purge_call(&m),
    ];
    for env in &envs {
        assert_eq!(
            env.module.as_str(),
            "code",
            "{}:{} should target `code` module",
            env.module.as_str(),
            env.function.as_str()
        );
    }
}

/// `RpcEnvelope` is `Clone`.
#[test]
fn rpc_envelope_is_clone() {
    let env: RpcEnvelope = encode_all_loaded_call();
    let _clone = env.clone();
}
