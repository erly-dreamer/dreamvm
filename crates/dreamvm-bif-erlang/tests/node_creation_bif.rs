//! Focused correctness probe for `erlang:system_info(creation)` semantics.
//!
//! Verifies the three OTP-documented invariants for `node_creation`:
//!
//! 1. Fresh VM returns `0` (non-distributed / `nonode@nohost` convention).
//! 2. After `seed_node_creation`, the seeded value is returned.
//! 3. Two independent `VmRegistries` instances never bleed creation values.
//!
//! OTP reference: `erl_bif_info.c::system_info_2` `am_creation` arm --
//! `erts_bld_uint(&hp, NULL, erts_this_node->creation)`.
//! Non-distributed init: `erts_set_this_node(am_Noname, 0)` (dist.c).
//! Post-EPMD init: `erts_set_this_node(name, creation)` (dist.c:5036).

use std::sync::Arc;

use dreamvm_bif_erlang::{
    VmRegistries, clear_current_vm,
    lifecycle::{node_creation_value, seed_node_creation},
    set_current_vm,
};

#[test]
fn fresh_vm_creation_is_zero() {
    // OTP: `nonode@nohost` nodes have `erts_this_node->creation == 0`.
    let vm = Arc::new(VmRegistries::new().expect("qualified test VM clock"));
    set_current_vm(Arc::clone(&vm));
    let creation = node_creation_value();
    clear_current_vm();

    assert_eq!(
        creation, 0,
        "non-distributed VM must return creation=0 (OTP nonode@nohost convention)"
    );
}

#[test]
fn seeded_creation_is_returned() {
    // Post-EPMD registration: `erts_set_this_node(name, creation)`.
    let vm = Arc::new(VmRegistries::new().expect("qualified test VM clock"));
    seed_node_creation(&vm, 42);
    set_current_vm(Arc::clone(&vm));
    let creation = node_creation_value();
    clear_current_vm();

    assert_eq!(
        creation, 42,
        "node_creation_value must return the EPMD-assigned creation"
    );
}

#[test]
fn creation_isolates_per_vm() {
    // Two independent VmRegistries instances must not share creation state.
    let vm_a = Arc::new(VmRegistries::new().expect("qualified test VM clock"));
    let vm_b = Arc::new(VmRegistries::new().expect("qualified test VM clock"));

    seed_node_creation(&vm_a, 7);
    seed_node_creation(&vm_b, 99);

    set_current_vm(Arc::clone(&vm_a));
    let a_val = node_creation_value();
    clear_current_vm();

    set_current_vm(Arc::clone(&vm_b));
    let b_val = node_creation_value();
    clear_current_vm();

    assert_eq!(a_val, 7, "VM A creation must be 7");
    assert_eq!(b_val, 99, "VM B creation must be 99");
    assert_ne!(a_val, b_val, "creation values must not bleed between VMs");
}
