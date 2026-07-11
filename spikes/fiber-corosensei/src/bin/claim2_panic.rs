//! CLAIM 2: Panic propagation across the switch.
//!
//! A panic inside the coroutine must surface at the resume site as a normal
//! unwinding panic, catchable by catch_unwind. That is what maps to the
//! shipped {rust_panic, Msg} exit contract.

use corosensei::{Coroutine, CoroutineResult};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};

static DROPS: AtomicUsize = AtomicUsize::new(0);
struct Guard;
impl Drop for Guard {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

fn scenario_panic_after_suspend() {
    println!("- scenario: panic AFTER a suspend, caught at resume site");
    DROPS.store(0, Ordering::SeqCst);
    let mut co: Coroutine<(), i32, ()> = Coroutine::new(|yielder, ()| {
        let _g = Guard; // must drop during panic unwind
        yielder.suspend(1);
        yielder.suspend(2);
        panic!("boom inside fiber");
    });

    // First two resumes yield normally.
    match co.resume(()) {
        CoroutineResult::Yield(v) => println!("  [main] got yield {v}"),
        CoroutineResult::Return(_) => unreachable!(),
    }
    match co.resume(()) {
        CoroutineResult::Yield(v) => println!("  [main] got yield {v}"),
        CoroutineResult::Return(_) => unreachable!(),
    }

    // Third resume drives into the panic. It must surface HERE as an
    // unwinding panic catchable by catch_unwind.
    let caught = catch_unwind(AssertUnwindSafe(|| {
        co.resume(());
    }));
    assert!(caught.is_err(), "panic must propagate across the switch");
    let payload = caught.err().unwrap();
    let msg = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(|s| s.as_str()))
        .unwrap_or("<non-string payload>");
    println!("  [main] caught panic at resume site, payload = {msg:?}");
    assert!(msg.contains("boom inside fiber"), "payload must survive the switch");
    // The guard on the fiber stack must have been dropped during unwind.
    assert_eq!(DROPS.load(Ordering::SeqCst), 1, "stack guard dropped during panic unwind");
    println!("  PASS: panic surfaced with intact message; stack unwound\n");
}

fn scenario_coroutine_state_after_panic() {
    println!("- scenario: coroutine state after a panic");
    let mut co: Coroutine<(), (), ()> = Coroutine::new(|_y, ()| {
        panic!("immediate");
    });
    let caught = catch_unwind(AssertUnwindSafe(|| co.resume(())));
    assert!(caught.is_err());
    println!("  [main] after panic: done={} started={}", co.done(), co.started());
    assert!(co.done(), "a panicked coroutine is considered done");
    // Dropping a done coroutine must be safe (no re-unwind).
    drop(co);
    println!("  PASS: panicked coroutine is done and safe to drop\n");
}

fn scenario_panic_payload_typed() {
    println!("- scenario: non-string panic payload survives");
    #[derive(Debug)]
    struct MyErr(u32);
    let mut co: Coroutine<(), (), ()> = Coroutine::new(|_y, ()| {
        std::panic::panic_any(MyErr(42));
    });
    let caught = catch_unwind(AssertUnwindSafe(|| co.resume(())));
    let payload = caught.err().unwrap();
    let e = payload.downcast_ref::<MyErr>();
    println!("  [main] typed payload recovered = {e:?}");
    assert!(matches!(e, Some(MyErr(42))), "typed payload must cross the switch");
    println!("  PASS: arbitrary panic payload crosses the stack switch intact\n");
}

fn main() {
    println!("=== CLAIM 2: panic propagation across the switch ===\n");
    scenario_panic_after_suspend();
    scenario_coroutine_state_after_panic();
    scenario_panic_payload_typed();
    println!("=== CLAIM 2 VERIFIED ===");
}
