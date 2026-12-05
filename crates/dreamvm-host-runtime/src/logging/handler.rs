#![forbid(unsafe_code)]
//! Rust extension handlers attached to a VM backend.
//!
//! A backend offers every event an emitting caller passed to
//! [`emit`](crate::logging::backend::emit) to each registered [`LogHandler`].
//! Handlers run inline and should return quickly. This registry is a DREAM Rust
//! extension; OTP's `logger:add_handler/3` registry remains inside
//! `logger.beam` and has its own contract.

use crate::logging::event::LogEvent;

/// A consumer of log events beyond the default `tracing` bridge.
///
/// Implementors receive every event an emitting caller passed to `emit`.
/// Filtering is the caller's choice: callers that want the
/// [`allow`](crate::logging::backend::allow) gate run it before `emit`, and
/// `emit` does not re-check it, so an `emit` call reaches handlers at
/// whatever level the caller passed. Concurrent emissions from different
/// threads can invoke handlers concurrently. Delivery order is the order
/// this VM's `emit` calls interleave across its threads, not a global total
/// order. Handlers must be cheap and non-blocking: they run inline on the
/// emitting thread (the gen_event-notify analogue), so a slow handler slows
/// the logging caller, the same back-pressure shape OTP's synchronous
/// handlers have.
pub trait LogHandler: Send + Sync + 'static {
    /// A stable identifier used to replace or remove the handler.
    fn id(&self) -> &str;

    /// Handle one log event.
    fn handle(&self, event: &LogEvent);
}

/// Register an additional Rust handler on the current VM's backend.
///
/// A handler with an id already present replaces the existing one. On a
/// thread that runs no VM the handler is dropped; register it on a VM's
/// [`Backend`](crate::logging::Backend) with
/// [`Backend::add_handler`](crate::logging::Backend::add_handler) instead.
pub fn add_handler(handler: Box<dyn LogHandler>) {
    let _ = crate::logging::backend::with_backend(|backend| backend.add_handler(handler));
}

/// Remove a Rust handler by id from the current VM's backend. Returns `true`
/// if a handler was removed, and `false` on a thread that runs no VM.
pub fn remove_handler(id: &str) -> bool {
    crate::logging::backend::with_backend(|backend| backend.remove_handler(id)).unwrap_or(false)
}

/// The number of additional handlers registered on the current VM's backend,
/// `0` on a thread that runs no VM.
pub fn handler_count() -> usize {
    crate::logging::backend::with_backend(crate::logging::backend::Backend::handler_count)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logging::level::Level;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Counting {
        id: String,
        count: Arc<AtomicUsize>,
    }

    impl LogHandler for Counting {
        fn id(&self) -> &str {
            &self.id
        }
        fn handle(&self, _event: &LogEvent) {
            self.count.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn add_dispatch_remove() {
        let _vm = crate::logging::backend::enter_test_vm();
        let count = Arc::new(AtomicUsize::new(0));
        add_handler(Box::new(Counting {
            id: "test-handler-add-dispatch".to_string(),
            count: count.clone(),
        }));
        crate::logging::backend::emit(LogEvent::new(Level::Error, "x", Vec::new()));
        assert_eq!(count.load(Ordering::SeqCst), 1);

        assert!(remove_handler("test-handler-add-dispatch"));
        crate::logging::backend::emit(LogEvent::new(Level::Error, "y", Vec::new()));
        // No further increments after removal.
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn re_add_same_id_replaces() {
        let _vm = crate::logging::backend::enter_test_vm();
        let c1 = Arc::new(AtomicUsize::new(0));
        let c2 = Arc::new(AtomicUsize::new(0));
        add_handler(Box::new(Counting {
            id: "dup-id".to_string(),
            count: c1.clone(),
        }));
        add_handler(Box::new(Counting {
            id: "dup-id".to_string(),
            count: c2.clone(),
        }));
        crate::logging::backend::emit(LogEvent::new(Level::Info, "z", Vec::new()));
        // Only the second (replacement) handler fires.
        assert_eq!(c1.load(Ordering::SeqCst), 0);
        assert_eq!(c2.load(Ordering::SeqCst), 1);
        remove_handler("dup-id");
    }

    struct PanicsOnDrop;

    impl LogHandler for PanicsOnDrop {
        fn id(&self) -> &str {
            "test-handler-panics-on-drop"
        }
        fn handle(&self, _event: &LogEvent) {}
    }

    impl Drop for PanicsOnDrop {
        fn drop(&mut self) {
            panic!("hostile handler teardown");
        }
    }

    /// Removes a handler whose `Drop` panics; the registry's own guards
    /// recover a poisoned lock, so what this pins down is that the registry
    /// stays usable afterwards, including the removed handler's slot.
    #[test]
    fn a_panicking_handler_drop_leaves_the_registry_usable() {
        let _vm = crate::logging::backend::enter_test_vm();
        add_handler(Box::new(PanicsOnDrop));
        let removal = std::panic::catch_unwind(|| remove_handler("test-handler-panics-on-drop"));
        assert!(removal.is_err(), "the handler's own panic still propagates");

        assert_eq!(handler_count(), 0);
        crate::logging::backend::emit(LogEvent::new(Level::Info, "after", Vec::new()));
        let count = Arc::new(AtomicUsize::new(0));
        add_handler(Box::new(Counting {
            id: "test-handler-after-panic".to_string(),
            count: count.clone(),
        }));
        crate::logging::backend::emit(LogEvent::new(Level::Info, "again", Vec::new()));
        assert_eq!(count.load(Ordering::SeqCst), 1);
        remove_handler("test-handler-after-panic");
    }

    /// Removes itself on its first event.
    struct RemovesItself(Arc<AtomicUsize>);

    impl LogHandler for RemovesItself {
        fn id(&self) -> &str {
            "test-handler-removes-itself"
        }
        fn handle(&self, _event: &LogEvent) {
            self.0.fetch_add(1, Ordering::SeqCst);
            remove_handler(self.id());
        }
    }

    #[test]
    fn a_handler_can_remove_itself_while_handling() {
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _vm = crate::logging::backend::enter_test_vm();
            let count = Arc::new(AtomicUsize::new(0));
            add_handler(Box::new(RemovesItself(Arc::clone(&count))));
            crate::logging::backend::emit(LogEvent::new(Level::Info, "first", Vec::new()));
            crate::logging::backend::emit(LogEvent::new(Level::Info, "second", Vec::new()));
            let _ = done.send((count.load(Ordering::SeqCst), handler_count()));
        });
        let (handled, left) = finished
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("emitting does not deadlock on the handler registry");
        assert_eq!((handled, left), (1, 0));
    }

    /// Enters another VM's context while it handles an event.
    struct EntersAnotherVm;

    impl LogHandler for EntersAnotherVm {
        fn id(&self) -> &str {
            "test-handler-enters-another-vm"
        }
        fn handle(&self, _event: &LogEvent) {
            let other = dreamvm_resources::vm_settings::VmContext::new(Arc::new(
                dreamvm_resources::env_store::EnvStore::from_pairs::<_, &str, &str>([]),
            ));
            let _entered = dreamvm_resources::vm_settings::enter(other);
        }
    }

    #[test]
    fn a_handler_can_enter_another_vm_context() {
        let _vm = crate::logging::backend::enter_test_vm();
        add_handler(Box::new(EntersAnotherVm));
        crate::logging::backend::emit(LogEvent::new(Level::Info, "nested", Vec::new()));
        assert!(
            crate::logging::backend::recent_events()
                .iter()
                .any(|event| event.message == "nested"),
            "the event reaches the emitting VM's ring"
        );
    }
}
