//! CLAIM 5 (supplementary): Send / thread-migration and cross-thread drop.
//!
//! Questions:
//!  - Is thread migration type-forbidden or documented UB?
//!  - Can a coroutine be dropped (force_unwind) from a DIFFERENT thread than
//!    the one it ran/suspended on? (matters for kill paths)
//!
//! corosensei does NOT impl Send for Coroutine (by design). To even attempt a
//! cross-thread drop we must wrap it in an `unsafe impl Send` newtype -- which
//! is exactly the "you are asserting soundness yourself" boundary. We probe
//! whether the mechanics work when the coroutine holds NO thread-local state
//! (the condition the design pins to avoid).

use corosensei::Coroutine;
use std::sync::atomic::{AtomicUsize, Ordering};

static DROPS: AtomicUsize = AtomicUsize::new(0);
struct Guard;
impl Drop for Guard {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

// Compile-time probe: is Coroutine Send? We assert the NEGATIVE by only
// offering an unsafe-Send wrapper. If corosensei ever adds `impl Send`, this
// wrapper becomes redundant but still compiles.
struct AssertSend<T>(T);
unsafe impl<T> Send for AssertSend<T> {}
impl<T> AssertSend<T> {
    // Taking `self` forces the closure to capture the whole wrapper (Send),
    // defeating edition-2021 disjoint capture that would otherwise grab the
    // inner !Send Coroutine field directly.
    fn into_inner(self) -> T {
        self.0
    }
}

fn main() {
    println!("=== CLAIM 5: Send / thread-migration / cross-thread drop ===\n");

    println!("- Coroutine<_> does NOT implement Send (source: coroutine.rs comment");
    println!("  'Coroutine does not implement the Send trait'). Migration is");
    println!("  therefore TYPE-FORBIDDEN by default: you cannot move one to another");
    println!("  thread without an explicit `unsafe impl Send`. This is the belt");
    println!("  behind R5 pinning (the suspenders).\n");

    // Create on this thread, resume once (runs body on THIS thread), suspend.
    let mut co: Coroutine<(), (), ()> = Coroutine::new(|yielder, ()| {
        let _g = Guard;
        yielder.suspend(());
    });
    co.resume(());
    let origin = std::thread::current().id();
    println!("- created + suspended coroutine on thread {origin:?}");

    // Move it to another thread and drop it there (force_unwind on foreign
    // thread). We wrap in AssertSend to get past the !Send bound.
    let wrapped = AssertSend(co);
    let handle = std::thread::spawn(move || {
        let mut co = wrapped.into_inner();
        let here = std::thread::current().id();
        println!("  [worker] dropping/force_unwinding on thread {here:?}");
        co.force_unwind(); // unwind the suspended stack from a foreign thread
        println!("  [worker] force_unwind returned; done={}", co.done());
    });
    handle.join().unwrap();

    let n = DROPS.load(Ordering::SeqCst);
    println!("\n- destructors run during cross-thread force_unwind = {n}");
    if n == 1 {
        println!("  RESULT: cross-thread force_unwind MECHANICALLY WORKS for a");
        println!("  coroutine holding no thread-local state. It is UB only if the");
        println!("  stack captured a TLS address / thread-affine handle -- which is");
        println!("  precisely what pinning + the no-TLS-for-state rule forbid.");
    } else {
        println!("  RESULT: cross-thread drop did NOT run the destructor cleanly");
        println!("  (n={n}); kill-from-another-thread is unsafe here.");
    }
    println!("\n=== CLAIM 5 DONE ===");
}
