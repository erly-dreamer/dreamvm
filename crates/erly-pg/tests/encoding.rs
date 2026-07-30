//! Unit tests for `pg` BIF RPC envelope encoding.
//!
//! Verifies that each encoder produces the correct `(module, function, args)`
//! `RpcEnvelope`. Args lists are pattern-matched to confirm element shape.
//!
//! Per ADR 0017's test-allocation discipline, these tests are pure-function
//! sans-io; no `Adapter`, no `PgClient`. Lifecycle and real-OTP integration
//! tests live in `erly-pg-blocking`.

use erly_etf::Term;
use erly_otp_harness::mock::{atom, atom_term};
use erly_pg::{
    RpcEnvelope, default_scope, encode_get_local_members_call, encode_get_members_call,
    encode_join_call, encode_leave_call, encode_which_groups_call,
};
use erly_symbols::Pid;

fn extract_list_elements(t: &Term) -> &[Term] {
    match t {
        Term::List { elements, .. } => elements.as_slice(),
        Term::Nil => &[],
        _ => panic!("expected list, got {t:?}"),
    }
}

fn make_pid(serial: u32) -> Pid {
    Pid::new(atom("nonode@nohost"), 0, serial, 1)
}

// ---------------------------------------------------------------------------
// default_scope
// ---------------------------------------------------------------------------

#[test]
fn default_scope_is_pg() {
    assert_eq!(default_scope().as_str(), "pg");
}

#[test]
fn default_scope_round_trips() {
    let scope = default_scope();
    // Verify it's a valid OTP atom we can round-trip through Term::Atom.
    let t = Term::Atom(scope.clone());
    assert_eq!(t, atom_term("pg"));
}

// ---------------------------------------------------------------------------
// which_groups
// ---------------------------------------------------------------------------

#[test]
fn which_groups_module_and_function() {
    let env = encode_which_groups_call(atom("pg"));
    assert_eq!(env.module.as_str(), "pg");
    assert_eq!(env.function.as_str(), "which_groups");
}

#[test]
fn which_groups_args_is_list_with_scope_atom() {
    let env = encode_which_groups_call(atom("my_scope"));
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "which_groups takes 1 arg (scope)");
    assert_eq!(elems[0], atom_term("my_scope"));
}

#[test]
fn which_groups_label() {
    let env = encode_which_groups_call(atom("pg"));
    assert_eq!(env.label, "pg:which_groups");
}

#[test]
fn which_groups_default_scope_arg() {
    let env = encode_which_groups_call(default_scope());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[0], atom_term("pg"));
}

// ---------------------------------------------------------------------------
// get_members
// ---------------------------------------------------------------------------

#[test]
fn get_members_module_and_function() {
    let group = atom_term("my_group");
    let env = encode_get_members_call(atom("pg"), group);
    assert_eq!(env.module.as_str(), "pg");
    assert_eq!(env.function.as_str(), "get_members");
}

#[test]
fn get_members_args_two_elements_scope_and_group() {
    let group = atom_term("workers");
    let env = encode_get_members_call(atom("pg"), group.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 2, "get_members takes 2 args (scope, group)");
    assert_eq!(elems[0], atom_term("pg"));
    assert_eq!(elems[1], group);
}

#[test]
fn get_members_group_can_be_tuple() {
    // Groups are arbitrary terms; a tuple group should pass through unchanged.
    let group = Term::Tuple(vec![atom_term("shard"), Term::SmallInteger(1)]);
    let env = encode_get_members_call(atom("pg"), group.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[1], group);
}

#[test]
fn get_members_label() {
    let env = encode_get_members_call(atom("pg"), atom_term("g"));
    assert_eq!(env.label, "pg:get_members");
}

// ---------------------------------------------------------------------------
// get_local_members
// ---------------------------------------------------------------------------

#[test]
fn get_local_members_module_and_function() {
    let group = atom_term("my_group");
    let env = encode_get_local_members_call(atom("pg"), group);
    assert_eq!(env.module.as_str(), "pg");
    assert_eq!(env.function.as_str(), "get_local_members");
}

#[test]
fn get_local_members_args_two_elements_scope_and_group() {
    let group = atom_term("workers");
    let env = encode_get_local_members_call(atom("pg"), group.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(
        elems.len(),
        2,
        "get_local_members takes 2 args (scope, group)"
    );
    assert_eq!(elems[0], atom_term("pg"));
    assert_eq!(elems[1], group);
}

#[test]
fn get_local_members_label() {
    let env = encode_get_local_members_call(atom("pg"), atom_term("g"));
    assert_eq!(env.label, "pg:get_local_members");
}

// ---------------------------------------------------------------------------
// get_members vs get_local_members: same shape, different function
// ---------------------------------------------------------------------------

#[test]
fn members_and_local_members_differ_only_in_function() {
    let scope = atom("pg");
    let group = atom_term("g");
    let mem = encode_get_members_call(scope.clone(), group.clone());
    let loc = encode_get_local_members_call(scope.clone(), group.clone());
    assert_eq!(mem.module.as_str(), loc.module.as_str());
    assert_ne!(mem.function.as_str(), loc.function.as_str());
    // Args shape should be identical (same scope + group).
    assert_eq!(mem.args, loc.args);
}

// ---------------------------------------------------------------------------
// join
// ---------------------------------------------------------------------------

#[test]
fn join_module_and_function() {
    let env = encode_join_call(atom("pg"), atom_term("g"), std::iter::once(make_pid(1)));
    assert_eq!(env.module.as_str(), "pg");
    assert_eq!(env.function.as_str(), "join");
}

#[test]
fn join_args_scope_group_and_pid_list() {
    let group = atom_term("workers");
    let pid = make_pid(7);
    let env = encode_join_call(atom("pg"), group.clone(), std::iter::once(pid.clone()));
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 3, "join/3 takes 3 args (scope, group, pids)");
    assert_eq!(elems[0], atom_term("pg"));
    assert_eq!(elems[1], group);
    // Third arg is always a list of pids, even for a single pid.
    assert_eq!(
        extract_list_elements(&elems[2]),
        &[Term::Pid(pid)],
        "pids arg is a proper list"
    );
}

#[test]
fn join_multiple_pids_preserved_in_order() {
    let env = encode_join_call(
        atom("pg"),
        atom_term("g"),
        [make_pid(1), make_pid(2), make_pid(3)],
    );
    let elems = extract_list_elements(&env.args);
    let pids = extract_list_elements(&elems[2]);
    assert_eq!(pids.len(), 3);
    assert_eq!(pids[0], Term::Pid(make_pid(1)));
    assert_eq!(pids[2], Term::Pid(make_pid(3)));
}

#[test]
fn join_empty_pid_list_encodes_as_nil() {
    let env = encode_join_call(atom("pg"), atom_term("g"), std::iter::empty());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[2], Term::Nil, "empty pids list encodes as Nil");
}

#[test]
fn join_label() {
    let env = encode_join_call(atom("pg"), atom_term("g"), vec![make_pid(1)]);
    assert_eq!(env.label, "pg:join/3");
}

// ---------------------------------------------------------------------------
// leave
// ---------------------------------------------------------------------------

#[test]
fn leave_module_and_function() {
    let env = encode_leave_call(atom("pg"), atom_term("g"), std::iter::once(make_pid(1)));
    assert_eq!(env.module.as_str(), "pg");
    assert_eq!(env.function.as_str(), "leave");
}

#[test]
fn leave_args_scope_group_and_pid_list() {
    let group = atom_term("workers");
    let pid = make_pid(9);
    let env = encode_leave_call(atom("pg"), group.clone(), std::iter::once(pid.clone()));
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 3, "leave/3 takes 3 args (scope, group, pids)");
    assert_eq!(elems[0], atom_term("pg"));
    assert_eq!(elems[1], group);
    assert_eq!(extract_list_elements(&elems[2]), &[Term::Pid(pid)]);
}

#[test]
fn leave_label() {
    let env = encode_leave_call(atom("pg"), atom_term("g"), vec![make_pid(1)]);
    assert_eq!(env.label, "pg:leave/3");
}

#[test]
fn join_and_leave_differ_only_in_function() {
    let scope = atom("pg");
    let group = atom_term("g");
    let pids = vec![make_pid(1)];
    let j = encode_join_call(scope.clone(), group.clone(), pids.clone());
    let l = encode_leave_call(scope, group, pids);
    assert_eq!(j.module.as_str(), l.module.as_str());
    assert_ne!(j.function.as_str(), l.function.as_str());
    assert_eq!(j.args, l.args);
}

// ---------------------------------------------------------------------------
// RpcEnvelope is Clone
// ---------------------------------------------------------------------------

#[test]
fn rpc_envelope_is_clone() {
    let env: RpcEnvelope = encode_which_groups_call(atom("pg"));
    let clone = env.clone();
    assert_eq!(clone.module, env.module);
    assert_eq!(clone.function, env.function);
    assert_eq!(clone.args, env.args);
    assert_eq!(clone.label, env.label);
}
