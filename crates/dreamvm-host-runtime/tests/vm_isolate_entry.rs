//! `VmIsolate` entry points: what a call reports when the guest halts during
//! startup or runs past its turn limit.

#![cfg(feature = "beam")]
#![forbid(unsafe_code)]

use std::time::{Duration, Instant};

use dreamvm_host_runtime::core_vm::{ExecOutcome, IsolateBootError, VmIsolate, VmIsolateConfig};
use dreamvm_test::toolchain::OtpOraclePool;
use erly_etf::Term;

fn compile(source: &str) -> Vec<u8> {
    OtpOraclePool::global()
        .expect("pinned OTP toolchain required")
        .compile_erl(source, Duration::from_secs(15))
        .expect("erlc compile")
        .bytes
}

/// A stand-in for the kernel I/O helper whose setup halts the VM.
const HALTING_USER_IO_ERL: &str = r"
-module(dreamvm_user_io).
-export([ensure_kernel_io/0]).

ensure_kernel_io() -> erlang:halt(3).
";

#[test]
fn kernel_io_setup_that_halts_reports_an_error_and_stays_unready() {
    let mut vm = VmIsolate::with_config(VmIsolateConfig {
        schedulers: 1,
        multi_threaded: false,
        ..VmIsolateConfig::default()
    });
    // A loaded `dreamvm_user_io` takes the place of the embedded one.
    vm.load_bytes(&compile(HALTING_USER_IO_ERL), "dreamvm_user_io.beam")
        .expect("load stand-in");
    let err = vm
        .ensure_kernel_io()
        .expect_err("a halt during setup is not a ready kernel");
    assert!(
        matches!(&err, IsolateBootError::BeamLoad { detail, .. }
            if detail.contains("halted with status 3")),
        "{err:?}"
    );
    assert!(!vm.is_kernel_io_ready());
}

const SPINNER_ERL: &str = r"
-module(turn_limit_probe).
-export([spin/0, spinner/0]).

spin() ->
    register(spinner, self()),
    loop().

loop() -> loop().

spinner() -> whereis(spinner).
";

#[test]
fn threaded_call_past_its_turn_limit_stops_and_reaps_the_call() {
    let mut vm = VmIsolate::with_config(VmIsolateConfig {
        schedulers: 2,
        multi_threaded: true,
        max_turns: 200,
        ..VmIsolateConfig::default()
    });
    vm.load_bytes(&compile(SPINNER_ERL), "turn_limit_probe.beam")
        .expect("load probe");

    let started = Instant::now();
    let err = vm
        .run_scheduled_etf("turn_limit_probe", "spin", &[])
        .expect_err("an endless call exceeds its turn limit");
    assert!(
        matches!(
            &err,
            IsolateBootError::TurnLimitExceeded { max_turns: 200, mfa }
                if mfa == "turn_limit_probe:spin/0"
        ),
        "{err:?}"
    );
    // 200 turns of about 4,000 reductions each take milliseconds, not a
    // wall-clock fallback.
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "turn limit took {:?}",
        started.elapsed()
    );

    // The abandoned call no longer runs: its registered name is gone.
    assert_eq!(
        vm.run_scheduled_etf("turn_limit_probe", "spinner", &[])
            .expect("query spinner"),
        ExecOutcome::Value(Term::Atom(erly_symbols::Atom::known("undefined")))
    );
}
