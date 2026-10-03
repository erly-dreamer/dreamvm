//! Transfer and completion ownership for selected target-owned trace changes.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use dreamvm_error::{SelectedTraceChangeOutcome, YieldingTrace4Request};
use dreamvm_trace::registry::SelectedTraceSessionHandle;

#[derive(Default)]
struct CompletionState {
    result: Option<SelectedTraceChangeOutcome>,
    waker: Option<Waker>,
}

/// One word-free request retained until target-owner settlement.
///
/// The existing session handle pins its canonical session. A module tracer's
/// detached state remains owned by `request`; neither field borrows a process
/// heap. The service must release the registry guard before retiring this
/// holder or completing its acknowledgement.
#[doc(hidden)]
#[derive(Debug)]
pub struct SelectedTraceChangeRequest {
    /// Parsed operation and retained immutable module-tracer state.
    pub request: YieldingTrace4Request,
    /// `None` denotes the permanent default session used by public trace/3.
    pub session: Option<Arc<SelectedTraceSessionHandle>>,
    /// Unique reply producer completed after target-owner restoration.
    pub ack: SelectedTraceChangeAck,
}

/// Unique target-side producer for a selected trace-change answer.
///
/// Dropping an unserved producer settles `Retired`, never a successful change.
/// Completion wakes the caller only after releasing the container lock.
#[doc(hidden)]
pub struct SelectedTraceChangeAck {
    state: Arc<Mutex<CompletionState>>,
    armed: bool,
}

impl std::fmt::Debug for SelectedTraceChangeAck {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedTraceChangeAck")
            .field("armed", &self.armed)
            .finish_non_exhaustive()
    }
}

impl SelectedTraceChangeAck {
    /// Create one unique producer and its caller-side continuation wait.
    #[must_use]
    pub fn channel() -> (Self, SelectedTraceChangeWait) {
        let state = Arc::new(Mutex::new(CompletionState::default()));
        (
            Self {
                state: Arc::clone(&state),
                armed: true,
            },
            SelectedTraceChangeWait { state },
        )
    }

    /// Publish the target-owner outcome exactly once after owner restoration.
    pub fn complete(mut self, result: SelectedTraceChangeOutcome) {
        self.armed = false;
        self.settle(result);
    }

    fn settle(&self, result: SelectedTraceChangeOutcome) {
        let wake = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(
                state.result.is_none(),
                "one trace-change producer settles once"
            );
            state.result = Some(result);
            state.waker.take()
        };
        if let Some(waker) = wake {
            waker.wake();
        }
    }
}

impl Drop for SelectedTraceChangeAck {
    fn drop(&mut self) {
        if self.armed {
            self.settle(SelectedTraceChangeOutcome::Retired);
        }
    }
}

/// Caller-side wait retaining only the unique completion cell.
///
/// Polling never acquires a process or trace-registry owner. Cancellation drops
/// this wait without publishing any effect or changing target ownership.
#[doc(hidden)]
pub struct SelectedTraceChangeWait {
    state: Arc<Mutex<CompletionState>>,
}

impl Future for SelectedTraceChangeWait {
    type Output = SelectedTraceChangeOutcome;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let candidate = context.waker().clone();
        let replacement = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(result) = state.result {
                return Poll::Ready(result);
            }
            if state
                .waker
                .as_ref()
                .is_none_or(|waker| !waker.will_wake(context.waker()))
            {
                state.waker.replace(candidate)
            } else {
                None
            }
        };
        drop(replacement);
        Poll::Pending
    }
}
