//! Integration tests for `VmIsolate` preemption slice-reduction configuration,
//! live updates, and sandboxed isolate `Cooperative` rejection.

#![cfg(feature = "beam-std")]
#![forbid(unsafe_code)]

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_host_runtime::core_vm::{
    ExecOutcome, IsolateBootError, IsolateConfig, PrevalidatedBootImage, SlicePolicy,
    SlicePolicyError, SnapshotDecodeError, VmIsolate, VmIsolateConfig,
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

/// Preempted scheduler turns recorded after `seen`, and the newest flight-event
/// sequence number per scheduler. Sequence numbers count per scheduler.
fn preemptions_since(vm: &VmIsolate, seen: &[u64]) -> (usize, Vec<u64>) {
    let events = vm.dir().snapshot_all_flight_rings(usize::MAX);
    let mut newest = seen.to_vec();
    let mut count = 0;
    for ev in &events {
        let sched = usize::from(ev.sched_id);
        if newest.len() <= sched {
            newest.resize(sched + 1, 0);
        }
        if ev.seq > seen.get(sched).copied().unwrap_or(0)
            && ev.kind == dreamvm_core_actor::FlightKind::SchedOut
            && ev.deschedule_reason() == dreamvm_core_actor::DescheduleReason::Preempt
        {
            count += 1;
        }
        newest[sched] = newest[sched].max(ev.seq);
    }
    (count, newest)
}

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
    let cfg = VmIsolateConfig {
        slice_policy: SlicePolicy::Preemptive(NonZeroU32::new(200).unwrap()),
        ..VmIsolateConfig::default()
    };
    let mut vm = VmIsolate::with_config(cfg);
    assert_eq!(
        vm.slice_policy(),
        SlicePolicy::Preemptive(NonZeroU32::new(200).unwrap())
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
        SlicePolicy::Preemptive(NonZeroU32::new(50).unwrap())
    );

    let out = vm
        .run_scheduled_etf("slice_probe", "sum_to", &[Term::Integer(1_000)])
        .expect("run preemptive");
    assert_eq!(out, ExecOutcome::Value(Term::Integer(500_500)));

    vm.set_slice_policy(SlicePolicy::Cooperative)
        .expect("enable cooperative");
    assert_eq!(vm.slice_policy(), SlicePolicy::Cooperative);
    assert_eq!(handle.load_turn_budget(), u32::MAX);

    let coop_out = vm
        .run_scheduled_etf("slice_probe", "sum_to", &[Term::Integer(1_000)])
        .expect("run cooperative");
    assert_eq!(coop_out, ExecOutcome::Value(Term::Integer(500_500)));
}

#[test]
fn core_vm_multi_scheduler_live_slice_budget_update_succeeds() {
    let beam = compile_slice_probe();
    let mut vm = VmIsolate::with_config(VmIsolateConfig {
        schedulers: 2,
        multi_threaded: true,
        slice_policy: SlicePolicy::Preemptive(NonZeroU32::new(100).unwrap()),
        ..VmIsolateConfig::default()
    });
    vm.load_bytes(&beam, "slice_probe.beam")
        .expect("load probe");

    let (_, seen) = preemptions_since(&vm, &[]);
    let out1 = vm
        .run_scheduled_etf("slice_probe", "sum_to", &[Term::Integer(500)])
        .expect("run multi 100");
    assert_eq!(out1, ExecOutcome::Value(Term::Integer(125_250)));
    // About 500 reductions do not fit one 100-reduction slice.
    let (preempted, seen) = preemptions_since(&vm, &seen);
    assert!(
        preempted > 0,
        "sum_to(500) must be preempted at a 100-reduction budget"
    );

    vm.set_slice_reductions(NonZeroU32::new(5_000).unwrap())
        .expect("live update on multi pool");
    assert_eq!(vm.slice_budget_handle().load_turn_budget(), 5_000);
    assert_eq!(
        vm.slice_policy(),
        SlicePolicy::Preemptive(NonZeroU32::new(5_000).unwrap())
    );
    // A guest call runs under the updated preemptive budget before the policy
    // changes again.
    let updated = vm
        .run_scheduled_etf("slice_probe", "sum_to", &[Term::Integer(500)])
        .expect("run multi 5000");
    assert_eq!(updated, ExecOutcome::Value(Term::Integer(125_250)));
    // The scheduler worker applies the new budget: the same call now fits one
    // slice.
    let (preempted, _) = preemptions_since(&vm, &seen);
    assert_eq!(
        preempted, 0,
        "a 5,000-reduction budget must not preempt sum_to(500)"
    );

    vm.set_slice_policy(SlicePolicy::Cooperative)
        .expect("cooperative on multi pool");
    let out2 = vm
        .run_scheduled_etf("slice_probe", "sum_to", &[Term::Integer(500)])
        .expect("run multi cooperative");
    assert_eq!(out2, ExecOutcome::Value(Term::Integer(125_250)));
}

#[test]
fn sandboxed_isolates_reject_cooperative_slice_policy() {
    let mut base = VmIsolate::with_config(VmIsolateConfig::default());
    let image: Arc<PrevalidatedBootImage> = Arc::new(
        base.capture_snapshot_before_listen()
            .expect("capture empty snapshot"),
    );

    let iso_cfg = IsolateConfig::default().with_slice_policy(SlicePolicy::Cooperative);
    match VmIsolate::new_sandboxed_isolate(iso_cfg.clone()) {
        Err(IsolateBootError::SlicePolicy(SlicePolicyError::CooperativeUnsupportedInIsolate)) => {}
        Err(other) => panic!("unexpected error from new_sandboxed_isolate: {other}"),
        Ok(_) => panic!("new_sandboxed_isolate must reject cooperative"),
    }

    match VmIsolate::isolate_from_snapshot(&image, iso_cfg) {
        Err(SnapshotDecodeError::RehydrateFailed(msg))
            if msg.contains(&SlicePolicyError::CooperativeUnsupportedInIsolate.to_string()) => {}
        Err(other) => panic!("unexpected error from isolate_from_snapshot: {other}"),
        Ok(_) => panic!("isolate_from_snapshot must reject cooperative"),
    }
}
