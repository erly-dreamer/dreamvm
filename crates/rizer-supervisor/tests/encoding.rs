//! Unit tests for `supervisor` BIF RPC envelope encoding.
//!
//! Verifies that each encoder produces the correct `(module, function, args)`
//! `RpcEnvelope`. Args lists are pattern-matched to confirm element shape.
//!
//! Per ADR 0017's test-allocation discipline, these tests are pure-function
//! sans-io; no `Adapter`, no `SupervisorClient`. Lifecycle and real-OTP
//! integration tests live in `rizer-supervisor-blocking`.

use rizer_etf::Term;
use rizer_otp_harness::mock::{atom, atom_term};
use rizer_supervisor::{
    RpcEnvelope, encode_count_children_call, encode_delete_child_call,
    encode_get_callback_module_call, encode_get_childspec_call, encode_restart_child_call,
    encode_terminate_child_call, encode_which_children_call, sup_local, sup_pid,
};
use rizer_symbols::Pid;

fn extract_list_elements(t: &Term) -> &[Term] {
    match t {
        Term::List { elements, .. } => elements.as_slice(),
        Term::Nil => &[],
        _ => panic!("expected list, got {t:?}"),
    }
}

fn make_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 0, 0, 1)
}

// ---------------------------------------------------------------------------
// which_children
// ---------------------------------------------------------------------------

#[test]
fn which_children_module_and_function() {
    let env = encode_which_children_call(atom_term("my_sup"));
    assert_eq!(env.module.as_str(), "supervisor");
    assert_eq!(env.function.as_str(), "which_children");
}

#[test]
fn which_children_args_has_one_element() {
    let env = encode_which_children_call(atom_term("my_sup"));
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "which_children takes 1 arg (sup_ref)");
}

#[test]
fn which_children_passes_sup_ref_through() {
    let sup_ref = atom_term("my_supervisor");
    let env = encode_which_children_call(sup_ref.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[0], sup_ref);
}

#[test]
fn which_children_label() {
    let env = encode_which_children_call(atom_term("s"));
    assert_eq!(env.label, "supervisor:which_children");
}

// ---------------------------------------------------------------------------
// count_children
// ---------------------------------------------------------------------------

#[test]
fn count_children_module_and_function() {
    let env = encode_count_children_call(atom_term("my_sup"));
    assert_eq!(env.module.as_str(), "supervisor");
    assert_eq!(env.function.as_str(), "count_children");
}

#[test]
fn count_children_args_has_one_element() {
    let env = encode_count_children_call(atom_term("my_sup"));
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1);
}

#[test]
fn count_children_label() {
    let env = encode_count_children_call(atom_term("s"));
    assert_eq!(env.label, "supervisor:count_children");
}

// ---------------------------------------------------------------------------
// get_childspec
// ---------------------------------------------------------------------------

#[test]
fn get_childspec_module_and_function() {
    let env = encode_get_childspec_call(atom_term("my_sup"), atom_term("child1"));
    assert_eq!(env.module.as_str(), "supervisor");
    assert_eq!(env.function.as_str(), "get_childspec");
}

#[test]
fn get_childspec_args_has_two_elements() {
    let env = encode_get_childspec_call(atom_term("my_sup"), atom_term("child1"));
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 2, "get_childspec takes 2 args (sup_ref, id)");
}

#[test]
fn get_childspec_passes_sup_ref_and_id_through() {
    let sup = atom_term("my_sup");
    let id = atom_term("worker1");
    let env = encode_get_childspec_call(sup.clone(), id.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[0], sup);
    assert_eq!(elems[1], id);
}

#[test]
fn get_childspec_with_integer_id() {
    let id = Term::SmallInteger(42);
    let env = encode_get_childspec_call(atom_term("my_sup"), id.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[1], id);
}

#[test]
fn get_childspec_label() {
    let env = encode_get_childspec_call(atom_term("s"), atom_term("c"));
    assert_eq!(env.label, "supervisor:get_childspec");
}

// ---------------------------------------------------------------------------
// sup_local / sup_pid helpers
// ---------------------------------------------------------------------------

#[test]
fn sup_local_produces_atom_term() {
    let name = rizer_symbols::Atom::from_utf8(b"my_sup").unwrap();
    let term = sup_local(name.clone());
    assert_eq!(term, Term::Atom(name));
}

#[test]
fn sup_pid_produces_pid_term() {
    let pid = make_pid();
    let term = sup_pid(pid.clone());
    assert_eq!(term, Term::Pid(pid));
}

#[test]
fn which_children_with_sup_pid() {
    let pid = make_pid();
    let sup_ref = sup_pid(pid.clone());
    let env = encode_which_children_call(sup_ref.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[0], sup_ref);
}

// ---------------------------------------------------------------------------
// Distinct encoders: module/function combinations differ
// ---------------------------------------------------------------------------

#[test]
fn three_encoders_produce_distinct_function_names() {
    let s = atom_term("sup");
    let e1 = encode_which_children_call(s.clone());
    let e2 = encode_count_children_call(s.clone());
    let e3 = encode_get_childspec_call(s.clone(), atom_term("id"));
    assert_eq!(e1.module.as_str(), "supervisor");
    assert_eq!(e2.module.as_str(), "supervisor");
    assert_eq!(e3.module.as_str(), "supervisor");
    assert_ne!(e1.function.as_str(), e2.function.as_str());
    assert_ne!(e1.function.as_str(), e3.function.as_str());
    assert_ne!(e2.function.as_str(), e3.function.as_str());
}

// ---------------------------------------------------------------------------
// RpcEnvelope is Clone
// ---------------------------------------------------------------------------

#[test]
fn rpc_envelope_is_clone() {
    let env: RpcEnvelope = encode_which_children_call(atom_term("sup"));
    let _clone = env.clone();
}

#[test]
fn count_children_envelope_is_clone() {
    let env: RpcEnvelope = encode_count_children_call(atom_term("sup"));
    let _clone = env.clone();
}

#[test]
fn get_childspec_envelope_is_clone() {
    let env: RpcEnvelope = encode_get_childspec_call(atom_term("sup"), atom_term("child"));
    let _clone = env.clone();
}

// ---------------------------------------------------------------------------
// restart_child / terminate_child / delete_child (destructive verbs)
// ---------------------------------------------------------------------------

#[test]
fn restart_child_module_and_function() {
    let env = encode_restart_child_call(atom_term("sup"), atom_term("child"));
    assert_eq!(env.module.as_str(), "supervisor");
    assert_eq!(env.function.as_str(), "restart_child");
    assert_eq!(env.label, "supervisor:restart_child");
    assert_eq!(extract_list_elements(&env.args).len(), 2);
}

#[test]
fn terminate_child_module_and_function() {
    let env = encode_terminate_child_call(atom_term("sup"), atom_term("child"));
    assert_eq!(env.module.as_str(), "supervisor");
    assert_eq!(env.function.as_str(), "terminate_child");
    assert_eq!(env.label, "supervisor:terminate_child");
    assert_eq!(extract_list_elements(&env.args).len(), 2);
}

#[test]
fn delete_child_module_and_function() {
    let env = encode_delete_child_call(atom_term("sup"), atom_term("child"));
    assert_eq!(env.module.as_str(), "supervisor");
    assert_eq!(env.function.as_str(), "delete_child");
    assert_eq!(env.label, "supervisor:delete_child");
    assert_eq!(extract_list_elements(&env.args).len(), 2);
}

// ---------------------------------------------------------------------------
// get_callback_module (takes a pid(), not a sup_ref())
// ---------------------------------------------------------------------------

#[test]
fn get_callback_module_module_and_function() {
    let env = encode_get_callback_module_call(make_pid());
    assert_eq!(env.module.as_str(), "supervisor");
    assert_eq!(env.function.as_str(), "get_callback_module");
    assert_eq!(env.label, "supervisor:get_callback_module");
}

#[test]
fn get_callback_module_arg_is_the_pid() {
    let pid = make_pid();
    let env = encode_get_callback_module_call(pid.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "get_callback_module takes 1 arg (pid)");
    assert_eq!(
        elems[0],
        Term::Pid(pid),
        "the sole arg is the supervisor pid"
    );
}
