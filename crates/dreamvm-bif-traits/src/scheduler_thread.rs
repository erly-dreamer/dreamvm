//! Rustler-call scheduler-thread classification.
//!
//! This is deliberately a dispatch-boundary marker, not a scheduler-loop
//! flag. DREAM enters it only while executing Rustler-compatible normal NIFs,
//! dirty NIF worker bodies, and module-load callbacks. Unmanaged host threads,
//! direct off-slot shim calls, and unrelated DREAM-native BIFs remain outside.

use std::cell::Cell;
use std::marker::PhantomData;
use std::rc::Rc;

thread_local! {
    static RUSTLER_SCHEDULER_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Whether the current call is executing in a Rustler scheduler context.
///
/// This is the runtime seam behind `rustler::thread::is_scheduler_thread`.
/// It intentionally says nothing about arbitrary work running on the same OS
/// thread before or after the guarded Rustler callback.
///
/// Rustler compatibility seam. DREAM-native code should use the explicit
/// environment or process context supplied to its callback; this query does
/// not prove scheduler ownership and grants no runtime authority.
#[doc(hidden)]
#[inline]
pub fn is_scheduler_thread() -> bool {
    RUSTLER_SCHEDULER_DEPTH.with(|depth| depth.get() != 0)
}

/// Run `body` in one nested Rustler scheduler context.
///
/// The private guard restores the prior depth during ordinary return and stack
/// unwinding. Its `Rc` marker keeps it `!Send`, so a context can never be
/// entered on one thread and cleared on another.
///
/// Rustler compatibility seam. Only generated Rustler dispatch and its
/// runtime adapter should install this marker; DREAM-native code should use
/// the callback context it is passed.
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
    use std::sync::{Arc, Barrier};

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

        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let child = {
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            std::thread::spawn(move || {
                assert!(!is_scheduler_thread());
                with_scheduler_thread(|| {
                    entered.wait();
                    assert!(is_scheduler_thread());
                    release.wait();
                });
                assert!(!is_scheduler_thread());
            })
        };
        entered.wait();
        assert!(!is_scheduler_thread());
        release.wait();
        child.join().expect("concurrent query");
        assert!(!is_scheduler_thread());
    }
}
