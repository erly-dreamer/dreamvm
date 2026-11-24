//! Integration tests for `CoreVm` preemption slice-reduction configuration,
//! live updates, and sandboxed isolate `Cooperative` rejection.

#![cfg(feature = "beam")]
#![forbid(unsafe_code)]

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_host_runtime::core_vm::{
    CoreExecOutcome, CoreSlicePolicy, CoreSlicePolicyError, CoreVm, CoreVmConfig, CoreVmError,
    IsolateConfig, PrevalidatedBootImage, SnapshotDecodeError,
};
use dreamvm_test::toolchain::OtpOraclePool;
use erly_etf::Term;

const SLICE_PROBE_ERL: &str = r#"
-module(slice_probe).
-export([sum_to/1]).

sum_to(N) -> sum_to(N, 0).
sum_to(0, Acc) -> Acc;
sum_to(N, Acc) -> sum_to(N - 1, Acc + N).
"#;

fn compile_slice_probe() -> Vec<u8> {
    let oracle = OtpOraclePool::global().expect("pinned OTP toolchain required");
    oracle
        .compile_erl(SLICE_PROBE_ERL, Duration::from_secs(15))
        .expect("erlc compile slice_probe")
        .bytes
}

#[test]
fn core_vm_slice_policy_defaults_live_updates_and_cooperative_execution() {
    let beam = compile_slice_probe();
    let cfg = CoreVmConfig {
        slice_policy: CoreSlicePolicy::Preemptive(NonZeroU32::new(200).unwrap()),
        ..CoreVmConfig::default()
    };
    let mut vm = CoreVm::with_config(cfg);
    assert_eq!(
        vm.slice_policy(),
        CoreSlicePolicy::Preemptive(NonZeroU32::new(200).unwrap())
    );
    let handle = vm.slice_budget_handle();
    assert_eq!(handle.load_turn_budget(), 200);

    vm.load_bytes(&beam, "slice_probe.beam")
        .expect("load probe");

    vm.set_slice_reductions(NonZeroU32::new(50).unwrap())
        .expect("set 50 reductions");
    assert_eq!(handle.load_turn_budget(), 50);
    assert_eq!(
        vm.slice_policy(),
        CoreSlicePolicy::Preemptive(NonZeroU32::new(50).unwrap())
    );

    let out = vm
        .run_scheduled_etf("slice_probe", "sum_to", &[Term::Integer(1_000)])
        .expect("run preemptive");
    assert_eq!(out, CoreExecOutcome::Value(Term::Integer(500_500)));

    vm.set_slice_policy(CoreSlicePolicy::Cooperative)
        .expect("enable cooperative");
    assert_eq!(vm.slice_policy(), CoreSlicePolicy::Cooperative);
    assert_eq!(handle.load_turn_budget(), u32::MAX);

    let coop_out = vm
        .run_scheduled_etf("slice_probe", "sum_to", &[Term::Integer(1_000)])
        .expect("run cooperative");
    assert_eq!(coop_out, CoreExecOutcome::Value(Term::Integer(500_500)));
}

#[test]
fn core_vm_multi_scheduler_live_slice_budget_update_succeeds() {
    let beam = compile_slice_probe();
    let mut vm = CoreVm::with_config(CoreVmConfig {
        schedulers: 2,
        multi_threaded: true,
        slice_policy: CoreSlicePolicy::Preemptive(NonZeroU32::new(100).unwrap()),
        ..CoreVmConfig::default()
    });
    vm.load_bytes(&beam, "slice_probe.beam")
        .expect("load probe");

    let out1 = vm
        .run_scheduled_etf("slice_probe", "sum_to", &[Term::Integer(500)])
        .expect("run multi 100");
    assert_eq!(out1, CoreExecOutcome::Value(Term::Integer(125_250)));

    vm.set_slice_reductions(NonZeroU32::new(5_000).unwrap())
        .expect("live update on multi pool");
    assert_eq!(vm.slice_budget_handle().load_turn_budget(), 5_000);

    vm.set_slice_policy(CoreSlicePolicy::Cooperative)
        .expect("cooperative on multi pool");
    let out2 = vm
        .run_scheduled_etf("slice_probe", "sum_to", &[Term::Integer(500)])
        .expect("run multi cooperative");
    assert_eq!(out2, CoreExecOutcome::Value(Term::Integer(125_250)));
}

#[test]
fn sandboxed_isolates_reject_cooperative_slice_policy() {
    let mut base = CoreVm::with_config(CoreVmConfig::default());
    let image: Arc<PrevalidatedBootImage> = Arc::new(
        base.capture_snapshot_before_listen()
            .expect("capture empty snapshot"),
    );

    let iso_cfg = IsolateConfig::default().with_slice_policy(CoreSlicePolicy::Cooperative);
    match CoreVm::new_sandboxed_isolate(iso_cfg.clone()) {
        Err(CoreVmError::SlicePolicy(CoreSlicePolicyError::CooperativeUnsupportedInIsolate)) => {}
        Err(other) => panic!("unexpected error from new_sandboxed_isolate: {other}"),
        Ok(_) => panic!("new_sandboxed_isolate must reject cooperative"),
    }

    match CoreVm::isolate_from_snapshot(&image, iso_cfg) {
        Err(SnapshotDecodeError::RehydrateFailed(msg))
            if msg.contains(&CoreSlicePolicyError::CooperativeUnsupportedInIsolate.to_string()) => {
        }
        Err(other) => panic!("unexpected error from isolate_from_snapshot: {other}"),
        Ok(_) => panic!("isolate_from_snapshot must reject cooperative"),
    }
}
