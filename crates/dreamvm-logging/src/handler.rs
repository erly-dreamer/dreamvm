//! The additional-handler registry: the `gen_event`-style fan-out for
//! handlers added beyond the default `tracing` bridge.
//!
//! ## What this is and is not
//!
//! OTP's `logger` keeps a set of handlers; each log event that passes the
//! primary filter is offered to every handler. The legacy `error_logger` event
//! manager (`gen_event`) is one such consumer: code that calls
//! `error_logger:add_report_handler/1` registers a `gen_event` handler that
//! receives the legacy `{error_report, GL, {Pid, Type, Report}}` tuples
//! (`error_logger.erl:321-327` `notify/5` -> `gen_event:notify/2`).
//!
//! DREAM's *default* handler is the direct `tracing` bridge in
//! `crate::backend` -- the low-latency hot path. This module provides the
//! **additional-handler** surface: a registry of [`LogHandler`] trait objects
//! that `emit` fans out to after the default bridge. It is the integration
//! point for `logger:add_handler/3` and `error_logger:add_report_handler/1`:
//! a handler registered here observes the same events the gen_event backplane
//! would, with the same fan-out semantics (every handler sees every passing
//! event), without DREAM having to schedule a separate handler process on the
//! hot log path.
//!
//! This is the additive-extension half of the scope-doc open question (default
//! = direct callback; user-added handlers = registry fan-out). A future chunk
//! can back a [`LogHandler`] with a real DREAM `gen_event` process when a
//! consumer needs the process-isolation guarantee; the trait boundary is the
//! seam for that.

use std::sync::{OnceLock, RwLock};

use crate::event::LogEvent;

/// A consumer of log events beyond the default `tracing` bridge.
///
/// Implementors receive every event that passed the primary `allow/2` gate, in
/// emit order. Handlers must be cheap and non-blocking: they run inline on the
/// emitting thread (the gen_event-notify analogue), so a slow handler slows the
/// logging caller -- the same back-pressure shape OTP's synchronous handlers
/// have.
pub trait LogHandler: Send + Sync + 'static {
    /// A stable identifier for this handler (the `logger:add_handler/3`
    /// `HandlerId`). Used to remove the handler later.
    fn id(&self) -> &str;

    /// Handle one log event.
    fn handle(&self, event: &LogEvent);
}

/// The global additional-handler registry.
fn registry() -> &'static RwLock<Vec<Box<dyn LogHandler>>> {
    static REGISTRY: OnceLock<RwLock<Vec<Box<dyn LogHandler>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| RwLock::new(Vec::new()))
}

/// Register an additional handler (`logger:add_handler/3` /
/// `error_logger:add_report_handler/1`).
///
/// A handler with an id already present replaces the existing one, matching
/// OTP's `add_handler` semantics (re-adding the same id updates the config).
pub fn add_handler(handler: Box<dyn LogHandler>) {
    let mut handlers = registry()
        .write()
        .expect("logger handler registry poisoned");
    let id = handler.id().to_string();
    if let Some(slot) = handlers.iter_mut().find(|h| h.id() == id) {
        *slot = handler;
    } else {
        handlers.push(handler);
    }
}

/// Remove a handler by id (`logger:remove_handler/1`). Returns `true` if a
/// handler was removed.
pub fn remove_handler(id: &str) -> bool {
    let mut handlers = registry()
        .write()
        .expect("logger handler registry poisoned");
    let before = handlers.len();
    handlers.retain(|h| h.id() != id);
    handlers.len() != before
}

/// The number of additional handlers currently registered.
pub fn handler_count() -> usize {
    registry()
        .read()
        .expect("logger handler registry poisoned")
        .len()
}

/// Fan an event out to every registered additional handler. Called by
/// `crate::backend::emit` after the default `tracing` bridge.
pub(crate) fn dispatch(event: &LogEvent) {
    let handlers = registry().read().expect("logger handler registry poisoned");
    for handler in handlers.iter() {
        handler.handle(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::level::Level;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, MutexGuard};

    // These tests mutate the process-global handler registry, so they cannot
    // run concurrently: one test's `dispatch()` would otherwise observe the
    // other's half-applied add/replace. Serialize them on a shared guard
    // (recovering from poisoning so one panicking test doesn't fail the rest).
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn serialize() -> MutexGuard<'static, ()> {
        TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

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
        let _guard = serialize();
        let count = Arc::new(AtomicUsize::new(0));
        add_handler(Box::new(Counting {
            id: "test-handler-add-dispatch".to_string(),
            count: count.clone(),
        }));
        dispatch(&LogEvent::new(Level::Error, "x", Vec::new()));
        assert_eq!(count.load(Ordering::SeqCst), 1);

        assert!(remove_handler("test-handler-add-dispatch"));
        dispatch(&LogEvent::new(Level::Error, "y", Vec::new()));
        // No further increments after removal.
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn re_add_same_id_replaces() {
        let _guard = serialize();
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
        dispatch(&LogEvent::new(Level::Info, "z", Vec::new()));
        // Only the second (replacement) handler fires.
        assert_eq!(c1.load(Ordering::SeqCst), 0);
        assert_eq!(c2.load(Ordering::SeqCst), 1);
        remove_handler("dup-id");
    }
}
