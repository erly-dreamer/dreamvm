//! Smoke test verifying `dreamvm-native::embed` slice-policy re-exports.

#![forbid(unsafe_code)]

use std::num::NonZeroU32;

use dreamvm_native::embed::{
    DEFAULT_SLICE_REDUCTIONS, SliceBudgetHandle, SlicePolicy, SlicePolicyError, Vm, VmConfig,
};

#[test]
fn native_embed_reexports_slice_policy_surface() {
    assert_eq!(DEFAULT_SLICE_REDUCTIONS, 4_000);
    let vm = Vm::start_blocking(VmConfig::new().slice_reductions(NonZeroU32::new(500).unwrap()))
        .expect("start vm");
    let node = vm.node().clone();
    let handle: SliceBudgetHandle = node.slice_budget_handle();
    assert_eq!(handle.load_turn_budget(), 500);
    assert_eq!(
        node.slice_policy(),
        SlicePolicy::Preemptive(NonZeroU32::new(500).unwrap())
    );
    let _ = vm.stop_blocking();
    assert_eq!(
        node.set_slice_reductions(NonZeroU32::new(100).unwrap())
            .unwrap_err(),
        SlicePolicyError::VmStopped
    );
}
