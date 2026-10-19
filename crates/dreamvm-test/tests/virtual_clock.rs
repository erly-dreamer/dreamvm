//! Pillar-3 virtual time: a `receive ... after` timeout tested deterministically
//! and in milliseconds instead of waiting out its wall-clock deadline.
//!
//! The status quo this replaces is a `timer:sleep`-laden / `assert_receive`
//! timeout test tuned to CI load: the suite either sleeps the full timeout
//! (slow) or shortens it and flakes. Here the test VM owns its clock. It freezes
//! virtual time, spawns a heartbeat monitor that parks on a 30-second timeout,
//! proves the timeout does NOT fire while time is frozen, then advances virtual
//! time across the deadline and observes the timeout fire at once. A 30-second
//! timeout resolves in milliseconds, deterministically, with no wall-clock wait.

use std::time::{Duration, Instant};

mod common;

use dreamvm_test::{LiveVm, OwnedTerm, TestVmError, Vm};

/// A 30-second heartbeat timeout, fired deterministically by advancing virtual
/// time rather than by sleeping.
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(30);

/// The number of retry attempts the compression dogfood's worker makes.
const RETRY_ATTEMPTS: i64 = 10;

/// A retry worker that waits a 30-second backoff between attempts and, after
/// exhausting them, reports how many it made. In real time this is
/// `RETRY_ATTEMPTS * 30 s` of pure sleeping -- the canonical CI-flaky timeout
/// test. Under timeout compression the whole loop resolves in milliseconds with
/// no explicit `advance`: each `timer:sleep` (a compiled `receive ... after`)
/// fires the instant the VM would otherwise sit idle waiting for it.
const RETRY_WORKER: &str = "-module(retry_worker).\n\
-export([start/2]).\n\
start(Sink, Attempts) ->\n\
    spawn(fun() -> attempt(Sink, Attempts, 0) end).\n\
attempt(Sink, 0, Made) ->\n\
    Sink ! {exhausted, Made};\n\
attempt(Sink, Left, Made) ->\n\
    timer:sleep(30000),\n\
    attempt(Sink, Left - 1, Made + 1).\n";

#[test]
fn frozen_time_holds_a_receive_after_timeout_until_virtual_time_advances() {
    // The monitor is compiled bytecode, so the OTP code path must resolve. Skip
    // cleanly where no OTP root is configured, as the inline-source suite does.
    let mut vm = match Vm::with_otp() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!("SKIP: no OTP root");
            return;
        }
        Err(e) => panic!("{e}"),
    };
    vm.load_erl(common::HEARTBEAT_MONITOR)
        .expect("compile the heartbeat monitor");
    let vm = LiveVm::start_with_virtual_clock(vm).expect("virtual-clock live VM starts");
    let clock = vm.clock().expect("VM started virtual-clock capable");
    let sink = vm.sink();

    // Freeze BEFORE the monitor arms its timer, so its deadline is measured
    // against held virtual time.
    clock.freeze();
    assert!(clock.is_frozen());

    // Start the monitor: it announces `armed` and parks on the 30-second timer.
    let _ = vm
        .eval_erl_with(
            "heartbeat_monitor:start(Sink).",
            &[("Sink", OwnedTerm::portable_atom(sink.clone()))],
            Duration::from_secs(5),
        )
        .expect("start the heartbeat monitor");

    // `armed` proves the receive-after timer is parked at its virtual deadline.
    let armed: erly_symbols::Atom = vm.assert_received_within(Duration::from_secs(5));
    assert_eq!(armed.as_str(), "armed");

    // Under frozen time the deadline never passes, so nothing fires no matter
    // how long the test itself takes.
    vm.assert_no_message();

    // Advance across the deadline. The parked scheduler re-checks virtual now
    // and expires the now-due timer within milliseconds -- no wall-clock wait.
    let started = Instant::now();
    clock.advance(HEARTBEAT_TIMEOUT);

    let (tag, seq): (erly_symbols::Atom, i64) = vm.assert_received_within(Duration::from_secs(5));
    let elapsed = started.elapsed();

    assert_eq!((tag.as_str(), seq), ("heartbeat_timeout", 1));
    // The whole 30-second timeout resolved without a 30-second wait: the elapsed
    // real time is a small fraction of the virtual deadline. The generous bound
    // absorbs CI load while still proving virtual time did the work (the real
    // figure is milliseconds).
    assert!(
        elapsed < Duration::from_secs(5),
        "advancing a 30s virtual timeout should fire in ms, took {elapsed:?}"
    );
}

#[test]
fn timeout_compression_collapses_a_retry_loop_of_backoffs_to_milliseconds() {
    let mut vm = match Vm::with_otp() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!("SKIP: no OTP root");
            return;
        }
        Err(e) => panic!("{e}"),
    };
    vm.load_erl(RETRY_WORKER).expect("compile the retry worker");
    let vm = LiveVm::start_with_virtual_clock(vm).expect("virtual-clock live VM starts");
    let clock = vm.clock().expect("VM started virtual-clock capable");
    let sink = vm.sink();

    // Engage compression: an idle scheduler jumps virtual now to the next timer
    // deadline, so every backoff fires immediately -- no explicit advance, no
    // per-attempt synchronization.
    clock.compress();
    assert!(clock.is_compressing());

    let started = Instant::now();
    let _ = vm
        .eval_erl_with(
            "retry_worker:start(Sink, Attempts).",
            &[
                ("Sink", OwnedTerm::portable_atom(sink.clone())),
                (
                    "Attempts",
                    OwnedTerm::portable_small(RETRY_ATTEMPTS).unwrap(),
                ),
            ],
            Duration::from_secs(5),
        )
        .expect("start the retry worker");

    // The worker sleeps RETRY_ATTEMPTS * 30 s of virtual time in total; with
    // compression it reports exhaustion in milliseconds.
    let (tag, made): (erly_symbols::Atom, i64) = vm.assert_received_within(Duration::from_secs(5));
    let elapsed = started.elapsed();

    assert_eq!(tag.as_str(), "exhausted");
    assert_eq!(made, RETRY_ATTEMPTS, "every backoff attempt must have run");
    // Real-time proof: RETRY_ATTEMPTS * 30 s of virtual sleeping resolved far
    // under a single backoff. The bound is generous for CI; the real figure is
    // milliseconds.
    assert!(
        elapsed < Duration::from_secs(5),
        "compressing {RETRY_ATTEMPTS} x 30s backoffs should finish in ms, took {elapsed:?}"
    );
}

#[test]
fn a_vm_without_the_capability_refuses_the_clock() {
    // The verb surface is unreachable on a production-shaped VM: no capability,
    // no clock handle, a typed error rather than a silent real-time read.
    let vm = LiveVm::new();
    let err = vm
        .clock()
        .expect_err("a plain VM is not virtual-clock capable");
    assert!(
        err.to_string().contains("virtual-clock test capability"),
        "unexpected error text: {err}"
    );
}

/// Advances virtual time and then arms a `start_timer` and a `receive ... after`.
/// `in_one_slot/1` does all of it in one uninterrupted slot; `in_two_slots/1`
/// parks between the advance and the arming, so the arming runs in a later slot.
const SAME_SLOT_CLOCK: &str = "-module(same_slot_clock).\n\
-export([in_one_slot/1, in_two_slots/1]).\n\
in_one_slot(Sink) ->\n\
    spawn(fun() ->\n\
        ok = dreamvm_test:freeze(),\n\
        ok = dreamvm_test:advance(10000),\n\
        arm(Sink, one_slot)\n\
    end).\n\
in_two_slots(Sink) ->\n\
    spawn(fun() ->\n\
        register(same_slot_clock_second, self()),\n\
        ok = dreamvm_test:freeze(),\n\
        ok = dreamvm_test:advance(10000),\n\
        Sink ! {advanced, two_slots},\n\
        receive go -> ok end,\n\
        arm(Sink, two_slots)\n\
    end).\n\
arm(Sink, Tag) ->\n\
    erlang:start_timer(50, self(), x),\n\
    Sink ! {armed, Tag},\n\
    receive\n\
        {timeout, _, x} -> Sink ! {timer_fired, Tag}\n\
    after 70 -> Sink ! {after_fired, Tag}\n\
    end.\n";

/// A deadline is measured against the virtual time of the instant it is armed,
/// so advancing time and then arming a timer in the same slot behaves exactly
/// like advancing in one slot and arming in the next. A deadline taken from an
/// observation made before the advance would already be past and fire at once.
#[test]
fn arming_a_timer_after_an_advance_in_the_same_slot_matches_arming_in_a_later_slot() {
    let mut vm = match Vm::with_otp() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!("SKIP: no OTP root");
            return;
        }
        Err(e) => panic!("{e}"),
    };
    vm.load_erl(SAME_SLOT_CLOCK)
        .expect("compile the same-slot clock probe");
    let vm = LiveVm::start_with_virtual_clock(vm).expect("virtual-clock live VM starts");
    let clock = vm.clock().expect("VM started virtual-clock capable");
    let sink = vm.sink();
    let sink_binding = || [("Sink", OwnedTerm::portable_atom(sink.clone()))];

    let sequence = |tag: &str, start: &str, go: Option<&str>| {
        let _ = vm
            .eval_erl_with(start, &sink_binding(), Duration::from_secs(5))
            .expect("start the probe");
        if go.is_some() {
            let (tag, which): (erly_symbols::Atom, erly_symbols::Atom) =
                vm.assert_received_within(Duration::from_secs(5));
            assert_eq!((tag.as_str(), which.as_str()), ("advanced", "two_slots"));
            let _ = vm
                .eval_erl("same_slot_clock_second ! go.", Duration::from_secs(5))
                .expect("release the second slot");
        }
        let (armed, which): (erly_symbols::Atom, erly_symbols::Atom) =
            vm.assert_received_within(Duration::from_secs(5));
        assert_eq!((armed.as_str(), which.as_str()), ("armed", tag));
        // The clock is frozen at the advanced time: a deadline 50 ms past it
        // has not arrived, however long the test waits.
        vm.assert_no_message();
        clock.advance(Duration::from_millis(49));
        vm.assert_no_message();
        clock.advance(Duration::from_millis(1));
        let (fired, which): (erly_symbols::Atom, erly_symbols::Atom) =
            vm.assert_received_within(Duration::from_secs(5));
        (fired.as_str().to_owned(), which.as_str().to_owned())
    };

    let one = sequence("one_slot", "same_slot_clock:in_one_slot(Sink).", None);
    let two = sequence(
        "two_slots",
        "same_slot_clock:in_two_slots(Sink).",
        Some("go"),
    );
    assert_eq!(one, ("timer_fired".to_owned(), "one_slot".to_owned()));
    assert_eq!(two, ("timer_fired".to_owned(), "two_slots".to_owned()));
}
