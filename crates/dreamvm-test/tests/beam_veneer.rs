//! The BEAM-facing pillar-3 veneer (`dreamvm_test` / `DreamVM.Test.Clock`),
//! ADR 0036. Two acceptance properties:
//!
//! 1. **Absent, not disabled, on a production VM.** With no test capability,
//!    the `dreamvm_test` module is structurally absent:
//!    `erlang:function_exported/3` is false, `code:ensure_loaded/1` answers
//!    `{error, nofile}` (so `Code.ensure_loaded?/1` is false), and a call
//!    raises `undef` -- indistinguishable from a module that was never linked.
//! 2. **Works end to end on a clock-capable VM.** The `DreamVM.Test.Clock`
//!    Elixir companion drives virtual time from BEAM: freezing holds a
//!    `receive ... after` timeout, and advancing across the deadline fires it
//!    deterministically, in milliseconds rather than the wall-clock duration.

use std::time::{Duration, Instant};

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::ReprView;
use dreamvm_test::{
    Atom, CLOCK_COMPANION_BEAM, CLOCK_COMPANION_MODULE, LiveVm, OwnedTerm, TestVmError, Vm,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_test::{Exception, Term, register_rust_double};

/// A Rust double: sum its integer argument terms. Registered under `adder`, it
/// stands in for a BEAM adder and is reachable from BEAM as
/// `DreamVM.Test.rust(:adder, [..])` on a `doubles`-capable VM.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn adder(args: &[Term]) -> Result<Term, Exception> {
    let mut sum: i64 = 0;
    for arg in args {
        match arg.view() {
            ReprView::Int(n) => sum += n,
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    Ok(Term::int(sum))
}
#[cfg(not(feature = "term-heap-kernel-migration"))]
register_rust_double!("adder", adder);

/// A compiled monitor: announce `armed` (so the test can fence on it), then park
/// on a 30-second `receive ... after` and report the timeout. The announce and
/// the arm sit in one uninterrupted slot, so observing `armed` proves the timer
/// is parked at its virtual deadline. Compiled bytecode, because only a bytecode
/// `receive ... after` reads virtual time (an `erl_eval` one does not).
const HEARTBEAT_MONITOR: &str = "-module(heartbeat_monitor).\n\
-export([start/1]).\n\
start(Sink) ->\n\
    spawn(fun() ->\n\
        Sink ! armed,\n\
        receive after 30000 -> Sink ! {heartbeat_timeout, 1} end\n\
    end).\n";

#[test]
fn dreamvm_test_module_is_absent_on_a_production_vm() {
    let vm = match LiveVm::with_otp() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!("SKIP: no OTP root");
            return;
        }
        Err(e) => panic!("{e}"),
    };
    let sink = vm.sink();

    // function_exported/3 is false: the capability-gated BIF is not in this VM's
    // table, so introspection agrees it is absent.
    vm.eval_erl_with(
        "Sink ! erlang:function_exported(dreamvm_test, freeze, 0).",
        &[("Sink", OwnedTerm::portable_atom(sink.clone()))],
        Duration::from_secs(5),
    )
    .expect("function_exported eval");
    assert!(
        !vm.assert_received::<bool>(),
        "dreamvm_test:freeze/0 must not be function_exported on a production VM"
    );

    // code:ensure_loaded/1 (what Code.ensure_loaded?/1 calls) answers nofile:
    // no .beam, and no L2 native-module advertisement without the capability.
    vm.eval_erl_with(
        "Sink ! code:ensure_loaded(dreamvm_test).",
        &[("Sink", OwnedTerm::portable_atom(sink.clone()))],
        Duration::from_secs(5),
    )
    .expect("ensure_loaded eval");
    let (tag, reason): (Atom, Atom) = vm.assert_received();
    assert_eq!(
        (tag.as_str(), reason.as_str()),
        ("error", "nofile"),
        "dreamvm_test must not be advertised as loaded on a production VM"
    );

    // Calling the verb raises `undef` -- the module is not merely disabled.
    let called = vm.eval_erl("dreamvm_test:freeze().", Duration::from_secs(5));
    let error = called.expect_err("dreamvm_test:freeze() must raise on a production VM");
    assert!(
        error.to_string().contains("undef"),
        "expected an undef error, got: {error}"
    );
}

#[test]
fn clock_companion_drives_a_beam_timeout_deterministically_on_a_capable_vm() {
    let mut vm = match Vm::with_otp() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!("SKIP: no OTP root");
            return;
        }
        Err(e) => panic!("{e}"),
    };
    vm.load_beam(CLOCK_COMPANION_BEAM)
        .expect("load the DreamVM.Test.Clock companion");
    vm.load_erl(HEARTBEAT_MONITOR)
        .expect("compile the heartbeat monitor");
    let vm = LiveVm::start_with_virtual_clock(vm).expect("virtual-clock live VM starts");
    let sink = vm.sink();

    let call_companion = |verb: &str| format!("'{CLOCK_COMPANION_MODULE}':{verb}.");

    // Freeze virtual time through the Elixir companion, before the monitor arms.
    vm.eval_erl(&call_companion("freeze()"), Duration::from_secs(5))
        .expect("companion freeze");

    vm.eval_erl_with(
        "heartbeat_monitor:start(Sink).",
        &[("Sink", OwnedTerm::portable_atom(sink.clone()))],
        Duration::from_secs(5),
    )
    .expect("start the heartbeat monitor");

    // `armed` proves the receive-after timer is parked at its virtual deadline.
    let armed: Atom = vm.assert_received_within(Duration::from_secs(5));
    assert_eq!(armed.as_str(), "armed");

    // Frozen: the 30-second timeout does not fire no matter how long we wait.
    vm.assert_no_message();

    // Advance across the deadline through the companion; the timeout fires in ms.
    let started = Instant::now();
    vm.eval_erl(&call_companion("advance(30000)"), Duration::from_secs(5))
        .expect("companion advance");

    let (tag, seq): (Atom, i64) = vm.assert_received_within(Duration::from_secs(5));
    let elapsed = started.elapsed();

    assert_eq!((tag.as_str(), seq), ("heartbeat_timeout", 1));
    assert!(
        elapsed < Duration::from_secs(5),
        "a 30s BEAM timeout driven by the companion should fire in ms, took {elapsed:?}"
    );
}

#[test]
fn rust_double_verb_is_absent_without_the_doubles_capability() {
    // `dreamvm_test:rust/2` is capability-gated on `doubles`. On a VM without it
    // (a plain OTP VM), the verb is absent. The capability controls whether
    // BEAM advertises this native entry.
    let vm = match LiveVm::with_otp() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!("SKIP: no OTP root");
            return;
        }
        Err(e) => panic!("{e}"),
    };
    let sink = vm.sink();
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let sink_term = Term::atom(sink.clone());
    #[cfg(feature = "term-heap-kernel-migration")]
    let sink_term = OwnedTerm::portable_atom(sink.clone());

    vm.eval_erl_with(
        "Sink ! erlang:function_exported(dreamvm_test, rust, 2).",
        &[("Sink", sink_term)],
        Duration::from_secs(5),
    )
    .expect("function_exported eval");
    assert!(
        !vm.assert_received::<bool>(),
        "dreamvm_test:rust/2 must not be function_exported without the doubles capability"
    );

    let called = vm.eval_erl("dreamvm_test:rust(adder, [1, 2]).", Duration::from_secs(5));
    let error = called.expect_err("dreamvm_test:rust/2 must raise without the capability");
    assert!(
        error.to_string().contains("undef"),
        "expected an undef error, got: {error}"
    );
}

#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn rust_double_is_callable_from_elixir_on_a_doubles_capable_vm() {
    let mut vm = match Vm::with_otp() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!("SKIP: no OTP root");
            return;
        }
        Err(e) => panic!("{e}"),
    };
    // Grant the `doubles` capability and load the companion; no clock needed.
    vm.enable_test_capability("doubles");
    vm.load_beam(CLOCK_COMPANION_BEAM)
        .expect("load the DreamVM.Test.Clock companion");
    let vm = LiveVm::start(vm).expect("doubles-capable live VM starts");
    let sink = vm.sink();

    // Call the registered Rust `adder` double through the Elixir companion,
    // end to end: BEAM -> DreamVM.Test.rust/2 -> :dreamvm_test.rust/2 -> the Rust
    // fn -> a result term back to BEAM.
    vm.eval_erl_with(
        &format!("Sink ! '{CLOCK_COMPANION_MODULE}':rust(adder, [20, 22])."),
        &[("Sink", Term::atom(sink.clone()))],
        Duration::from_secs(5),
    )
    .expect("call the rust double via the companion");

    assert_eq!(
        vm.assert_received_within::<i64>(Duration::from_secs(5)),
        42,
        "the adder double should sum its arguments"
    );
}
