//! `dreamvm_native:get_state/1,2` on the SDK host VM.
//!
//! `dreamvm_native_contract` is real bytecode: its targets speak the
//! `{system, From, get_state}` protocol by hand so every reply shape, timeout
//! and exit is under the probe's control.

#![cfg(feature = "beam")]

use std::time::Duration;

use dreamvm_host_runtime::{ShutdownOutcome, Vm, VmConfig, atom};
use erly_symbols::Atom;

fn boot() -> Vm {
    Vm::start_blocking(
        VmConfig::new()
            .with_beam_bytes(include_bytes!("../fixtures/dreamvm_native_contract.beam").to_vec()),
    )
    .expect("VM boots with the get_state contract fixture")
}

fn probe(vm: &Vm, function: &str) -> Atom {
    vm.node()
        .eval_blocking(
            "dreamvm_native_contract",
            function,
            &[] as &[i64],
            Duration::from_secs(10),
        )
        .expect("probe runs")
}

#[test]
fn get_state_follows_the_documented_contract() {
    let vm = boot();
    for function in ["replies", "gone", "timeout", "caller_errors", "mailbox"] {
        assert_eq!(probe(&vm, function), atom("ok"), "{function}");
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
