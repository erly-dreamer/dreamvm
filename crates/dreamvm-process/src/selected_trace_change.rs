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
pub struct SelectedTraceChangeRequest {
    /// Parsed operation and retained immutable module-tracer state.
    pub request: YieldingTrace4Request,
    /// `None` denotes the permanent default session used by public trace/3.
    pub session: Option<Arc<SelectedTraceSessionHandle>>,
    /// Exact code exclusion retained through target work and caller cancellation.
    pub admission: Option<Arc<dyn dreamvm_bif_traits::SelectedTraceAdmissionCohort>>,
    /// Unique reply producer completed after target-owner restoration.
    pub ack: SelectedTraceChangeAck,
}

impl std::fmt::Debug for SelectedTraceChangeRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedTraceChangeRequest")
            .field("request", &self.request)
            .field("session", &self.session)
            .field("admitted", &self.admission.is_some())
            .field("ack", &self.ack)
            .finish()
    }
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

/// One caller continuation for an admitted target-owner trace change.
///
/// The source remains owned here through preparation refusal. Once accepted,
/// the target owns that exact source and this continuation retains only its
/// acknowledgement and canonical target identity. Repeated polls never replay
/// an accepted publication.
#[doc(hidden)]
pub struct SelectedTraceChangeContinuation {
    target: dreamvm_term::Pid,
    source: Option<SelectedTraceChangeRequest>,
    wait: SelectedTraceChangeWait,
    refused: Option<SelectedTraceChangeOutcome>,
}

impl SelectedTraceChangeContinuation {
    /// Retain one parsed request and its existing session owner before admission.
    #[must_use]
    pub fn new(
        target: dreamvm_term::Pid,
        request: YieldingTrace4Request,
        session: Option<Arc<SelectedTraceSessionHandle>>,
    ) -> Self {
        let (ack, wait) = SelectedTraceChangeAck::channel();
        Self {
            target,
            source: Some(SelectedTraceChangeRequest {
                request,
                session,
                admission: None,
                ack,
            }),
            wait,
            refused: None,
        }
    }

    /// Advance admission or observe its already accepted target completion.
    ///
    /// `None` retains the exact continuation for another scheduler slice.
    /// Storage refusal retries the same source; a semantic refusal is retained
    /// without withdrawing it. No accepted publication is submitted again.
    ///
    /// # Errors
    ///
    /// A publication cleanup panic is returned intact for retirement outside
    /// the resident visit. The continuation selects `Retired` for subsequent
    /// polls and cannot repeat the accepted effect.
    pub fn step(
        &mut self,
        residents: &mut crate::ResidentOps<'_>,
    ) -> std::thread::Result<Option<SelectedTraceChangeOutcome>> {
        if let Some(outcome) = self.refused {
            return Ok(Some(outcome));
        }
        if self.source.is_some() {
            match residents.publish_selected_trace_change(&self.target, &mut self.source) {
                Ok(Ok(true)) => {}
                Ok(Ok(false)) => {
                    self.refused = Some(SelectedTraceChangeOutcome::TargetGone);
                    return Ok(self.refused);
                }
                Ok(Err(incident)) => {
                    self.refused = Some(SelectedTraceChangeOutcome::Retired);
                    return Err(incident);
                }
                Err(SelectedTraceChangeOutcome::Allocation) => return Ok(None),
                Err(outcome) => {
                    self.refused = Some(outcome);
                    return Ok(Some(outcome));
                }
            }
        }
        let mut context = Context::from_waker(Waker::noop());
        match Pin::new(&mut self.wait).poll(&mut context) {
            Poll::Ready(outcome) => Ok(Some(outcome)),
            Poll::Pending => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unserved_trace_change_producer_retires_its_waiter() {
        let (ack, mut wait) = SelectedTraceChangeAck::channel();
        let mut context = Context::from_waker(Waker::noop());
        assert_eq!(Pin::new(&mut wait).poll(&mut context), Poll::Pending);

        drop(ack);

        assert_eq!(
            Pin::new(&mut wait).poll(&mut context),
            Poll::Ready(SelectedTraceChangeOutcome::Retired)
        );
    }

    #[test]
    fn canceled_trace_change_caller_allows_target_completion() {
        let (ack, wait) = SelectedTraceChangeAck::channel();
        drop(wait);

        // The target still owns the unique producer after caller cancellation.
        // Completing it must not require a live receiver or publish retirement.
        ack.complete(SelectedTraceChangeOutcome::Applied { changed: true });
    }

    #[test]
    fn completed_trace_change_retains_its_exact_ready_answer() {
        let (ack, mut wait) = SelectedTraceChangeAck::channel();
        let answer = SelectedTraceChangeOutcome::Applied { changed: false };
        ack.complete(answer);

        let mut context = Context::from_waker(Waker::noop());
        assert_eq!(Pin::new(&mut wait).poll(&mut context), Poll::Ready(answer));
        assert_eq!(Pin::new(&mut wait).poll(&mut context), Poll::Ready(answer));
    }
}
