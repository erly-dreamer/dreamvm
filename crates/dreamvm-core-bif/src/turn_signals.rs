//! Signals a native function sends on behalf of the calling process during its turn.
//!
//! OTP keeps the signals one process sends to another in order, and a NIF's
//! `enif_send` from a process-bound environment is a signal from that process. A
//! scheduler turn collects the process's signals as turn events and dispatches them
//! when the turn ends, so a native send made while a BIF runs must join that sequence
//! rather than leave at once: otherwise `exit(P, R)` followed by a NIF send to `P`
//! arrives reversed.
//!
//! The scheduler opens a [`TurnScope`] for each turn. While it is open,
//! [`send_in_order`] queues the send on this thread, and every BIF return site takes
//! the queue ([`has_pending`], [`take`]) into the turn's events at its place. A send
//! outside any turn (a dirty NIF, a resource callback on another thread) has no turn
//! to join and is delivered at once.

use core::cell::{Cell, RefCell};
use core::marker::PhantomData;

/// A signal the calling process sends, delivered when the turn's events are dispatched.
pub type DeferredSignal = Box<dyn FnOnce() + Send>;

thread_local! {
    static TURN_OPEN: Cell<bool> = const { Cell::new(false) };
    static HAS_PENDING: Cell<bool> = const { Cell::new(false) };
    static PENDING: RefCell<Vec<DeferredSignal>> = const { RefCell::new(Vec::new()) };
}

/// A scheduler turn on this thread. Native sends made while it is open wait for the
/// turn's events; dropping it closes the turn.
///
/// The scope owns this thread's turn state, so it is neither `Send` nor `Sync`, and
/// at most one is open per thread.
#[must_use = "the turn closes when the scope is dropped"]
pub struct TurnScope(PhantomData<*const ()>);

impl TurnScope {
    /// Opens the turn.
    ///
    /// A turn does not nest: stepping another process or shard from inside a running
    /// turn on the same thread is unsupported. A runner that steps one must finish
    /// and drop the outer scope first, or step it on another thread.
    ///
    /// # Panics
    ///
    /// When a turn is already open on this thread: its drop would close the outer
    /// turn early and deliver the sends that turn still has to order.
    pub fn open() -> Self {
        assert!(
            !TURN_OPEN.replace(true),
            "a turn is already open on this thread"
        );
        Self(PhantomData)
    }
}

impl Drop for TurnScope {
    fn drop(&mut self) {
        TURN_OPEN.set(false);
        // Every return site takes the queue, so a turn never ends with one left. A
        // send a missed site left behind is delivered rather than lost.
        let left = take();
        debug_assert!(left.is_empty(), "a turn ended with native sends queued");
        left.into_iter().for_each(|signal| signal());
    }
}

/// Sends through `send` in order with the calling process's other signals: inside a
/// turn the send waits for the turn's events and counts as delivered, as an
/// `enif_send` to a live process does; outside one it runs now and reports its result.
pub fn send_in_order(send: impl FnOnce() -> bool + Send + 'static) -> bool {
    if !TURN_OPEN.get() {
        return send();
    }
    PENDING.with(|pending| {
        pending.borrow_mut().push(Box::new(move || {
            let _ = send();
        }));
    });
    HAS_PENDING.set(true);
    true
}

/// Whether native sends wait to be taken into the turn's events.
#[inline(always)]
#[must_use]
pub fn has_pending() -> bool {
    HAS_PENDING.get()
}

/// Takes the queued native sends, in send order.
#[must_use]
pub fn take() -> Vec<DeferredSignal> {
    if !HAS_PENDING.replace(false) {
        return Vec::new();
    }
    PENDING.with(|pending| core::mem::take(&mut *pending.borrow_mut()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn a_turn_queues_its_sends_in_order_and_a_send_outside_one_runs_at_once() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let record = |n: u32| {
            let log = Arc::clone(&log);
            move || {
                log.lock().unwrap().push(n);
                true
            }
        };
        assert!(send_in_order(record(0)));
        let turn = TurnScope::open();
        assert!(send_in_order(record(1)));
        assert!(send_in_order(record(2)));
        assert!(has_pending());
        assert_eq!(*log.lock().unwrap(), [0]);
        for signal in take() {
            signal();
        }
        assert!(!has_pending());
        drop(turn);
        assert!(send_in_order(record(3)));
        assert_eq!(*log.lock().unwrap(), [0, 1, 2, 3]);
    }

    #[test]
    fn the_scope_is_bound_to_its_thread() {
        // A `Send` (or `Sync`) scope would make these ambiguous (two applicable impls)
        // and fail to compile, so each compiles only while `TurnScope` lacks the trait.
        trait AmbiguousIfSend<A> {
            fn check() {}
        }
        impl<T: ?Sized> AmbiguousIfSend<()> for T {}
        impl<T: ?Sized + Send> AmbiguousIfSend<u8> for T {}
        <TurnScope as AmbiguousIfSend<_>>::check();

        trait AmbiguousIfSync<A> {
            fn check() {}
        }
        impl<T: ?Sized> AmbiguousIfSync<()> for T {}
        impl<T: ?Sized + Sync> AmbiguousIfSync<u8> for T {}
        <TurnScope as AmbiguousIfSync<_>>::check();
    }

    #[test]
    #[should_panic(expected = "a turn is already open on this thread")]
    fn a_second_scope_on_one_thread_is_refused() {
        let _outer = TurnScope::open();
        let _inner = TurnScope::open();
    }

    #[test]
    fn a_refused_scope_leaves_the_outer_turn_open() {
        let outer = TurnScope::open();
        let nested = std::panic::catch_unwind(TurnScope::open);
        assert!(nested.is_err());
        let ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&ran);
        assert!(send_in_order(move || {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            true
        }));
        // Still queued: the outer turn did not close when the inner open failed.
        assert!(has_pending());
        assert!(!ran.load(std::sync::atomic::Ordering::SeqCst));
        for signal in take() {
            signal();
        }
        drop(outer);
        assert!(ran.load(std::sync::atomic::Ordering::SeqCst));
    }
}
