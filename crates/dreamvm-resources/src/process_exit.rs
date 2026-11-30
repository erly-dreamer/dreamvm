//! Best-effort cleanup for resources that must survive until OS process exit.
//!
//! Normal VM shutdown still relies on ordinary ownership and `Drop`. This
//! registry covers only explicit hard termination through [`exit`] or
//! [`abort`], where Rust destructors do not run. Registrations are weak: the
//! registry never extends a VM resource's lifetime or makes independently
//! owned VMs share that resource.

use std::sync::{Arc, Mutex, OnceLock, Weak};

/// A live resource that can release its process-local operating-system state.
///
/// Implementations must be idempotent and best effort. Cleanup runs immediately
/// before the process terminates, so errors cannot be returned to an application.
#[doc(hidden)]
pub trait ProcessExitCleanup: Send + Sync + 'static {
    /// Release state that would otherwise be left behind by `process::exit`.
    fn cleanup_before_process_exit(&self);
}

type WeakCleanup = Weak<dyn ProcessExitCleanup>;

fn registry() -> &'static Mutex<Vec<WeakCleanup>> {
    static REGISTRY: OnceLock<Mutex<Vec<WeakCleanup>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(Vec::new()))
}

/// Register a weak reference to one independently owned cleanup target.
#[doc(hidden)]
pub fn register<T>(cleanup: &Arc<T>)
where
    T: ProcessExitCleanup,
{
    let erased = Arc::downgrade(cleanup);
    let mut registered = registry().lock().unwrap_or_else(|error| error.into_inner());
    registered.retain(|entry| entry.strong_count() != 0);
    registered.push(erased);
}

/// Run every cleanup target that is still owned elsewhere.
///
/// A broken cleanup must not prevent the remaining targets from running or
/// turn an intended exit into an unwind, so each callback is isolated. The
/// isolation also covers dropping the callback's panic payload and, when this
/// loop holds the last reference, the target's own destructor.
#[doc(hidden)]
pub fn run_registered_cleanups() {
    let cleanups = {
        let mut registered = registry().lock().unwrap_or_else(|error| error.into_inner());
        let live = registered
            .iter()
            .filter_map(Weak::upgrade)
            .collect::<Vec<_>>();
        registered.retain(|entry| entry.strong_count() != 0);
        live
    };

    for cleanup in cleanups {
        crate::native_panic::invoke_isolated(|| cleanup.cleanup_before_process_exit());
        // Retire the reference in its own boundary rather than inside the
        // callback's: a destructor that panicked while that callback unwound
        // would abort the process instead of letting it exit.
        crate::native_panic::invoke_isolated(move || drop(cleanup));
    }
}

/// Terminate the OS process after running registered best-effort cleanup.
#[doc(hidden)]
pub fn exit(code: i32) -> ! {
    run_registered_cleanups();
    std::process::exit(code)
}

/// Abort the OS process after running registered best-effort cleanup.
///
/// This is for an explicit application-requested abort such as
/// `erlang:halt(abort)`. It must not be called from an allocation-failure hook:
/// collecting cleanup targets and locking their state are not safe there.
#[doc(hidden)]
pub fn abort() -> ! {
    run_registered_cleanups();
    std::process::abort()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Counter(AtomicUsize);

    impl ProcessExitCleanup for Counter {
        fn cleanup_before_process_exit(&self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn registration_is_weak_and_live_targets_are_cleaned() {
        let dropped = Arc::new(Counter(AtomicUsize::new(0)));
        register(&dropped);
        drop(dropped);

        let live = Arc::new(Counter(AtomicUsize::new(0)));
        register(&live);
        run_registered_cleanups();

        assert_eq!(live.0.load(Ordering::Relaxed), 1);
    }

    /// Panics in its cleanup and again when its last reference drops.
    struct PanicsTwice;

    impl ProcessExitCleanup for PanicsTwice {
        fn cleanup_before_process_exit(&self) {
            panic!("cleanup failed");
        }
    }

    impl Drop for PanicsTwice {
        fn drop(&mut self) {
            panic!("destructor failed");
        }
    }

    /// The cleanup run owns a target's last reference once the target's owner
    /// lets go after registration snapshots it; its destructor stays contained.
    #[test]
    fn a_panicking_cleanup_and_its_final_destructor_stay_contained() {
        struct DropsOwnerDuringCleanup(Mutex<Option<Arc<PanicsTwice>>>);

        impl ProcessExitCleanup for DropsOwnerDuringCleanup {
            fn cleanup_before_process_exit(&self) {
                drop(self.0.lock().unwrap_or_else(|e| e.into_inner()).take());
            }
        }

        // Registration order is cleanup order: the first target releases the
        // owner's reference to the second, so the run holds its last one.
        let target = Arc::new(PanicsTwice);
        let owner = Arc::new(DropsOwnerDuringCleanup(Mutex::new(Some(Arc::clone(
            &target,
        )))));
        register(&owner);
        register(&target);
        drop(target);

        let after = Arc::new(Counter(AtomicUsize::new(0)));
        register(&after);
        run_registered_cleanups();

        assert_eq!(after.0.load(Ordering::Relaxed), 1);
    }
}
