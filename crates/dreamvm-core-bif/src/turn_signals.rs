//! Signals a native function sends on behalf of the calling process during its turn.
//!
//! OTP keeps the signals one process sends to another in order, and a NIF's
//! `enif_send` from a process-bound environment is a signal from that process. A
//! scheduler turn collects the process's signals as turn events and dispatches them
//! when the turn ends, so a native send made while a BIF runs must join that sequence
//! rather than leave at once: otherwise `exit(P, R)` followed by a NIF send to `P`
//! arrives reversed. The scheduler opens a scope with [`collect`] around each BIF it
//! dispatches and appends what the scope gathered to the turn's events; a send made
//! outside any scope (a dirty NIF, a resource callback) has no turn to join and is
//! delivered at once.

use core::cell::RefCell;

/// A signal the calling process sends, delivered when the turn's events are dispatched.
pub type DeferredSignal = Box<dyn FnOnce() + Send>;

thread_local! {
    /// The signals of the innermost open scope, or `None` outside every scope.
    static PENDING: RefCell<Option<Vec<DeferredSignal>>> = const { RefCell::new(None) };
}

/// Runs `body` in a scope that gathers the signals it sends, and returns them in
/// send order. Scopes nest: an inner scope's signals are its own.
pub fn collect<R>(body: impl FnOnce() -> R) -> (R, Vec<DeferredSignal>) {
    struct Restore(Option<Vec<DeferredSignal>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let outer = self.0.take();
            PENDING.with(|pending| *pending.borrow_mut() = outer);
        }
    }
    let outer = PENDING.with(|pending| pending.borrow_mut().replace(Vec::new()));
    let restore = Restore(outer);
    let result = body();
    let gathered = PENDING
        .with(|pending| pending.borrow_mut().take())
        .unwrap_or_default();
    drop(restore);
    (result, gathered)
}

/// Sends through `send` in order with the calling process's other signals: inside a
/// scope the send waits for the turn's events and counts as delivered, as an
/// `enif_send` to a live process does; outside one it runs now and reports its result.
pub fn send_in_order(send: impl FnOnce() -> bool + Send + 'static) -> bool {
    let unscoped = PENDING.with(|pending| match pending.borrow_mut().as_mut() {
        Some(signals) => {
            signals.push(Box::new(move || {
                let _ = send();
            }));
            None
        }
        None => Some(send),
    });
    unscoped.is_none_or(|send| send())
}

/// Whether no scope is open on this thread, as at the end of every turn.
#[must_use]
pub fn is_idle() -> bool {
    PENDING.with(|pending| pending.borrow().is_none())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn a_scope_gathers_its_sends_in_order_and_an_unscoped_send_runs_at_once() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let record = |n: u32| {
            let log = Arc::clone(&log);
            move || {
                log.lock().unwrap().push(n);
                true
            }
        };
        assert!(send_in_order(record(0)));
        let ((), gathered) = collect(|| {
            assert!(send_in_order(record(1)));
            let ((), inner) = collect(|| assert!(send_in_order(record(2))));
            assert_eq!(inner.len(), 1);
            for signal in inner {
                signal();
            }
            assert!(send_in_order(record(3)));
        });
        assert_eq!(*log.lock().unwrap(), [0, 2]);
        for signal in gathered {
            signal();
        }
        assert_eq!(*log.lock().unwrap(), [0, 2, 1, 3]);
        assert!(is_idle());
    }
}
