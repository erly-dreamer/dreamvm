//! Rustler-call scheduler-thread classification.
//!
//! This is deliberately a dispatch-boundary marker, not a scheduler-loop
//! flag. DREAM enters it only while executing Rustler-compatible normal NIFs,
//! dirty NIF worker bodies, resource callbacks, and module-load callbacks.
//! Unmanaged host threads, direct off-slot shim calls, and unrelated
//! DREAM-native BIFs remain outside.

use std::cell::Cell;
use std::marker::PhantomData;
use std::rc::Rc;

thread_local! {
    static RUSTLER_SCHEDULER_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Whether the current call is executing in a Rustler scheduler context.
///
/// Runtime seam behind `rustler::thread::is_scheduler_thread`.
#[doc(hidden)]
#[inline]
#[must_use]
pub fn is_scheduler_thread() -> bool {
    RUSTLER_SCHEDULER_DEPTH.with(|depth| depth.get() != 0)
}

/// Run `body` in one nested Rustler scheduler context.
///
/// The private `!Send` guard restores the prior depth during ordinary return
/// and stack unwinding.
#[doc(hidden)]
#[inline]
pub fn with_scheduler_thread<R>(body: impl FnOnce() -> R) -> R {
    let _guard = SchedulerThreadGuard::enter();
    body()
}

struct SchedulerThreadGuard {
    _not_send: PhantomData<Rc<()>>,
}

impl SchedulerThreadGuard {
    fn enter() -> Self {
        RUSTLER_SCHEDULER_DEPTH.with(|depth| {
            depth.set(
                depth
                    .get()
                    .checked_add(1)
                    .expect("Rustler scheduler-context nesting overflow"),
            );
        });
        Self {
            _not_send: PhantomData,
        }
    }
}

impl Drop for SchedulerThreadGuard {
    fn drop(&mut self) {
        RUSTLER_SCHEDULER_DEPTH.with(|depth| {
            let current = depth.get();
            debug_assert!(current != 0, "Rustler scheduler-context depth underflow");
            depth.set(current.saturating_sub(1));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn unmanaged_nested_and_restored_contexts_are_exact() {
        assert!(!is_scheduler_thread());
        with_scheduler_thread(|| {
            assert!(is_scheduler_thread());
            with_scheduler_thread(|| assert!(is_scheduler_thread()));
            assert!(is_scheduler_thread());
        });
        assert!(!is_scheduler_thread());
    }

    #[test]
    fn unwinding_restores_the_previous_context() {
        assert!(!is_scheduler_thread());
        let panic = std::panic::catch_unwind(|| {
            with_scheduler_thread(|| panic!("test unwind"));
        });
        assert!(panic.is_err());
        assert!(!is_scheduler_thread());

        with_scheduler_thread(|| {
            let panic = std::panic::catch_unwind(|| {
                with_scheduler_thread(|| panic!("nested test unwind"));
            });
            assert!(panic.is_err());
            assert!(is_scheduler_thread());
        });
        assert!(!is_scheduler_thread());
    }

    #[test]
    fn child_and_concurrent_threads_never_inherit_the_context() {
        with_scheduler_thread(|| {
            let child = std::thread::spawn(is_scheduler_thread);
            assert!(!child.join().expect("child query"));
            assert!(is_scheduler_thread());
        });

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let child = std::thread::spawn(move || {
            let before = is_scheduler_thread();
            let during = with_scheduler_thread(|| {
                let _ = entered_tx.send(());
                let inside = is_scheduler_thread();
                let _ = release_rx.recv();
                inside
            });
            let after = is_scheduler_thread();
            (before, during, after)
        });
        assert!(
            entered_rx.recv().is_ok(),
            "worker exited before entering scheduler context"
        );
        assert!(!is_scheduler_thread());
        let _ = release_tx.send(());
        let (before, during, after) = child.join().expect("concurrent query");
        assert!(!before);
        assert!(during);
        assert!(!after);
        assert!(!is_scheduler_thread());
    }
}
