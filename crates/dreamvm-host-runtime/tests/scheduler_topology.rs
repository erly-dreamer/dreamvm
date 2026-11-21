//! `VmConfig::scheduler_topology` starts the total and online counts it names, as
//! `erl +S Total:Online` does, and `erlang:system_flag(schedulers_online, N)` can later
//! bring the parked schedulers online.

#![cfg(feature = "beam")]

use std::time::Duration;

use dreamvm_host_runtime::{SchedulerTopology, ShutdownOutcome, Vm, VmConfig};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(10);

fn system_info(vm: &Vm, key: &str) -> i64 {
    vm.node()
        .eval_blocking(
            "erlang",
            "system_info",
            &[OwnedTerm::from_atom(Atom::known(key))],
            TIMEOUT,
        )
        .unwrap_or_else(|e| panic!("erlang:system_info({key}) answers: {e}"))
}

#[test]
fn a_topology_starts_its_online_count_and_system_flag_raises_it() {
    let topology = SchedulerTopology::with_online(4, 2).expect("valid topology");
    let vm = Vm::start_blocking(VmConfig::new().scheduler_topology(topology)).expect("VM boots");
    assert_eq!(system_info(&vm, "schedulers"), 4);
    assert_eq!(system_info(&vm, "schedulers_online"), 2);

    let previous: i64 = vm
        .node()
        .eval_blocking(
            "erlang",
            "system_flag",
            &[
                OwnedTerm::from_atom(Atom::known("schedulers_online")),
                OwnedTerm::from_i64(4),
            ],
            TIMEOUT,
        )
        .expect("system_flag(schedulers_online, 4)");
    assert_eq!(previous, 2);
    assert_eq!(system_info(&vm, "schedulers_online"), 4);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn a_topology_without_an_online_count_starts_every_scheduler() {
    let topology = SchedulerTopology::new(3).expect("valid topology");
    let vm = Vm::start_blocking(VmConfig::new().scheduler_topology(topology)).expect("VM boots");
    assert_eq!(system_info(&vm, "schedulers"), 3);
    assert_eq!(system_info(&vm, "schedulers_online"), 3);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
