//! Integration tests for SDK `VmConfig::slice_reductions`, `.cooperative_scheduling()`,
//! and live `Node::set_slice_reductions` / `Node::slice_budget_handle`.

#![cfg(feature = "runtime-base")]
#![forbid(unsafe_code)]

use std::num::NonZeroU32;

use dreamvm_host_runtime::{SlicePolicy, SlicePolicyError, Vm, VmConfig};

#[test]
fn sdk_vm_config_and_live_node_slice_reductions_control() {
    let cfg = VmConfig::new().slice_reductions(NonZeroU32::new(250).unwrap());
    let vm = Vm::start_blocking(cfg).expect("start vm");
    let node = vm.node().clone();

    assert_eq!(
        node.slice_policy(),
        SlicePolicy::Preemptive(NonZeroU32::new(250).unwrap())
    );
    assert_eq!(node.slice_reductions(), NonZeroU32::new(250));
    let handle = node.slice_budget_handle();
    assert_eq!(handle.load_turn_budget(), 250);

    node.set_slice_reductions(NonZeroU32::new(1_200).unwrap())
        .expect("update to 1200");
    assert_eq!(node.slice_reductions(), NonZeroU32::new(1_200));
    assert_eq!(handle.load_turn_budget(), 1_200);

    node.set_slice_policy(SlicePolicy::Cooperative)
        .expect("switch to cooperative");
    assert_eq!(node.slice_policy(), SlicePolicy::Cooperative);
    assert_eq!(node.slice_reductions(), None);
    assert_eq!(handle.load_turn_budget(), u32::MAX);

    let _ = vm.stop_blocking();

    assert_eq!(
        node.set_slice_reductions(NonZeroU32::new(400).unwrap())
            .unwrap_err(),
        SlicePolicyError::VmStopped
    );
    assert_eq!(
        node.set_slice_policy(SlicePolicy::Cooperative).unwrap_err(),
        SlicePolicyError::VmStopped
    );
}

#[test]
fn sdk_cooperative_scheduling_builder_sets_cooperative_policy() {
    let cfg = VmConfig::new().cooperative_scheduling();
    let vm = Vm::start_blocking(cfg).expect("start cooperative vm");
    let node = vm.node();
    assert_eq!(node.slice_policy(), SlicePolicy::Cooperative);
    assert_eq!(node.slice_reductions(), None);
    assert_eq!(node.slice_budget_handle().load_turn_budget(), u32::MAX);
    let _ = vm.stop_blocking();
}
