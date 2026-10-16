//! The one-shot result slot behind the crate's completion and reply families.

// Under `cfg(loom)` the lock and `Arc` are loom's model-checked equivalents so
// the introspection-reply harness explores every interleaving of the cell.
#[cfg(loom)]
use loom::sync::{Arc, Mutex, MutexGuard};
#[cfg(not(loom))]
use std::sync::{Arc, Mutex, MutexGuard};

pub(crate) struct ReplyCellState<T> {
    result: Option<T>,
    waker: Option<std::task::Waker>,
}

/// The one-shot result slot behind every reply family below: a unique
/// producer settles it once (the first settlement wins) and a caller-side wait
/// observes it. Each family chooses its own fail-closed result.
pub(crate) struct ReplyCell<T> {
    state: Arc<Mutex<ReplyCellState<T>>>,
}

impl<T> Clone for ReplyCell<T> {
    fn clone(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
        }
    }
}

impl<T> ReplyCell<T> {
    pub(crate) fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(ReplyCellState {
                result: None,
                waker: None,
            })),
        }
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, ReplyCellState<T>> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Record `result` unless one is already settled; hand back the waker to
    /// wake after the lock is released.
    pub(crate) fn settle(&self, result: T) -> Option<std::task::Waker> {
        let mut state = self.lock();
        if state.result.is_some() {
            return None;
        }
        state.result = Some(result);
        state.waker.take()
    }

    pub(crate) fn settle_and_wake(&self, result: T) {
        if let Some(waker) = self.settle(result) {
            waker.wake();
        }
    }

    pub(crate) fn is_ready(&self) -> bool {
        self.lock().result.is_some()
    }

    pub(crate) fn same_cell(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.state, &other.state)
    }

    pub(crate) fn register(state: &mut ReplyCellState<T>, context: &std::task::Context<'_>) {
        if state
            .waker
            .as_ref()
            .is_none_or(|registered| !registered.will_wake(context.waker()))
        {
            state.waker = Some(context.waker().clone());
        }
    }

    /// Consume the result once it is settled: the wait of a unique caller.
    pub(crate) fn poll_take(&self, context: &std::task::Context<'_>) -> std::task::Poll<T> {
        let mut state = self.lock();
        if let Some(result) = state.result.take() {
            return std::task::Poll::Ready(result);
        }
        Self::register(&mut state, context);
        std::task::Poll::Pending
    }
}

impl<T: Copy> ReplyCell<T> {
    pub(crate) fn peek(&self) -> Option<T> {
        self.lock().result
    }

    /// Observe a settled result without consuming it: the wait of a cloneable
    /// handle whose `result()` may be read repeatedly.
    pub(crate) fn poll_peek(&self, context: &std::task::Context<'_>) -> std::task::Poll<T> {
        let mut state = self.lock();
        if let Some(result) = state.result {
            return std::task::Poll::Ready(result);
        }
        Self::register(&mut state, context);
        std::task::Poll::Pending
    }
}
