#![cfg(feature = "beam")]

//! Cross-VM isolation for `cpu_sup:util` previous-sample state.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_os_mon::{CpuStat, UtilResult, UtilValue, parse_proc_stat, sample_util_snapshot};
use dreamvm_resources::os_monitor::OsMonitorConfig;
use dreamvm_sched::Scheduler;
use std::sync::Arc;

fn cpu(user: u64, idle: u64) -> Vec<CpuStat> {
    parse_proc_stat(&format!(
        "cpu  {user} 0 0 {idle} 0 0 0 0\ncpu0 {user} 0 0 {idle} 0 0 0 0\n"
    ))
}

fn busy(result: UtilResult) -> f64 {
    let UtilResult::One(desc) = result else {
        panic!("aggregate sample must return one descriptor")
    };
    let UtilValue::Summed(value) = desc.busy else {
        panic!("plain aggregate must return a summed busy value")
    };
    value
}

fn assert_pct(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-9,
        "expected {expected}% busy, got {actual}%"
    );
}

fn scheduler() -> Scheduler {
    Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock")
}

#[test]
fn two_vms_keep_independent_cpu_util_baselines_and_recreation_is_fresh() {
    let a = scheduler();
    let b = scheduler();
    let a_state = Arc::clone(&a.vm_registries().os_monitor);
    let b_state = Arc::clone(&b.vm_registries().os_monitor);
    assert!(
        !Arc::ptr_eq(&a_state, &b_state),
        "independent VMs must not share an OS-monitor state handle"
    );

    let a_config = OsMonitorConfig {
        memsup_check_interval_ms: 120_000_i64.into(),
        disksup_almost_full_percent: 37,
        ..OsMonitorConfig::default()
    };
    a_state.start_config(a_config);
    b_state.start_config(OsMonitorConfig::default());
    assert_eq!(a_state.memsup_check_interval_ms().to_string(), "120000");
    assert_eq!(b_state.memsup_check_interval_ms().to_string(), "60000");
    assert_eq!(a_state.disksup_almost_full_percent(), 37);
    assert_eq!(b_state.disksup_almost_full_percent(), 80);

    dreamvm_bif_erlang::set_current_vm(a.vm_registries());
    assert_pct(
        busy(sample_util_snapshot(cpu(100, 900), false, false)),
        10.0,
    );

    dreamvm_bif_erlang::set_current_vm(b.vm_registries());
    assert_pct(
        busy(sample_util_snapshot(cpu(800, 200), false, false)),
        80.0,
    );

    dreamvm_bif_erlang::set_current_vm(a.vm_registries());
    assert_pct(
        busy(sample_util_snapshot(cpu(200, 1_800), false, false)),
        10.0,
    );

    dreamvm_bif_erlang::set_current_vm(b.vm_registries());
    assert_pct(
        busy(sample_util_snapshot(cpu(900, 1_100), false, false)),
        10.0,
    );
    dreamvm_bif_erlang::clear_current_vm();

    drop(a);
    let recreated = scheduler();
    let recreated_state = Arc::clone(&recreated.vm_registries().os_monitor);
    assert!(
        !Arc::ptr_eq(&a_state, &recreated_state),
        "recreated VM must not retain the dropped VM's state handle"
    );
    dreamvm_bif_erlang::set_current_vm(recreated.vm_registries());
    assert_pct(busy(sample_util_snapshot(cpu(50, 950), false, false)), 5.0);
    dreamvm_bif_erlang::clear_current_vm();
}
