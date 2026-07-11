//! CLAIM 1: Forced cancellation runs destructors.
//!
//! A coroutine holds a Drop-instrumented value and suspends mid-stack.
//! We drop the coroutine (or call force_unwind) and verify Drop ran.
//! Also probes the panic-in-Drop double-panic story.

use corosensei::Coroutine;
use std::sync::atomic::{AtomicUsize, Ordering};

static DROPS: AtomicUsize = AtomicUsize::new(0);

struct Guard(&'static str);
impl Drop for Guard {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
        println!("  [drop] Guard({}) destructor ran", self.0);
    }
}

fn scenario_drop_suspended() {
    DROPS.store(0, Ordering::SeqCst);
    println!("- scenario: drop a coroutine suspended mid-stack");
    {
        let mut co: Coroutine<(), (), ()> = Coroutine::new(|yielder, ()| {
            // Two guards live on the coroutine stack across the suspend.
            let _outer = Guard("outer");
            let _inner = Guard("inner");
            println!("  [fiber] two guards on stack, about to suspend");
            yielder.suspend(()); // parks here, stack holds both guards
            println!("  [fiber] THIS SHOULD NOT PRINT if cancelled while suspended");
        });
        // Resume once to enter the body and reach the suspend point.
        co.resume(());
        assert!(co.started() && !co.done(), "coroutine must be suspended");
        println!("  [main] coroutine suspended; dropping it now");
    } // <- Drop runs here: force_unwind of the suspended stack
    let n = DROPS.load(Ordering::SeqCst);
    println!("  [main] destructors run during drop-of-suspended = {n}");
    assert_eq!(n, 2, "both stack guards must be dropped on forced cancel");
    println!("  PASS: forced cancellation unwound the suspended stack\n");
}

fn scenario_explicit_force_unwind() {
    DROPS.store(0, Ordering::SeqCst);
    println!("- scenario: explicit force_unwind() then observe done()");
    let mut co: Coroutine<(), (), ()> = Coroutine::new(|yielder, ()| {
        let _g = Guard("fu");
        yielder.suspend(());
    });
    co.resume(());
    co.force_unwind();
    println!("  [main] after force_unwind: done={} started={}", co.done(), co.started());
    assert_eq!(DROPS.load(Ordering::SeqCst), 1);
    assert!(co.done(), "force_unwind must mark the coroutine done");
    // Dropping an already-unwound coroutine must not double-drop.
    drop(co);
    assert_eq!(DROPS.load(Ordering::SeqCst), 1, "no double drop");
    println!("  PASS: explicit force_unwind ran destructor, idempotent with Drop\n");
}

fn scenario_never_resumed() {
    DROPS.store(0, Ordering::SeqCst);
    println!("- scenario: drop a coroutine that was NEVER resumed");
    {
        let _co: Coroutine<(), (), ()> = Coroutine::new(|yielder, ()| {
            let _g = Guard("never");
            yielder.suspend(());
        });
        // never resumed
    }
    // The closure never ran, so the Guard was never constructed: 0 drops.
    println!("  [main] drops for never-resumed = {}", DROPS.load(Ordering::SeqCst));
    assert_eq!(DROPS.load(Ordering::SeqCst), 0);
    println!("  PASS: never-resumed drop is clean (closure never entered)\n");
}

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_default();
    if mode == "panic-in-drop" {
        // Isolated process: a panic in a destructor DURING forced unwind.
        // Per corosensei docs, force_unwind aborting on failure -> this
        // should abort(). We run it in a child process so the harness sees
        // the abort without dying itself.
        println!("- scenario: panic-in-Drop during forced unwind (expect abort)");
        struct BadGuard;
        impl Drop for BadGuard {
            fn drop(&mut self) {
                panic!("destructor panic during unwind");
            }
        }
        let mut co: Coroutine<(), (), ()> = Coroutine::new(|yielder, ()| {
            let _b = BadGuard;
            yielder.suspend(());
        });
        co.resume(());
        println!("  [main] dropping coroutine whose destructor will panic...");
        drop(co); // double-panic path -> abort expected
        println!("  [main] SURVIVED drop (destructor panic did NOT abort)");
        return;
    }

    println!("=== CLAIM 1: forced cancellation runs destructors ===\n");
    scenario_drop_suspended();
    scenario_explicit_force_unwind();
    scenario_never_resumed();
    println!("=== CLAIM 1 VERIFIED ===");
}
