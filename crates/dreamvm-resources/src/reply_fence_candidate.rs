//! Private measured ACK ownership-transfer peer.
use super::*;

pub struct ResidentIntrospectReplyAck {
    cell: Option<ResidentIntrospectReplyCell>,
}

impl ResidentIntrospectReplyAck {
    /// Create one unique producer and its caller-side wait.
    #[must_use]
    pub fn channel() -> (Self, ResidentIntrospectReplyWait) {
        let cell = ResidentIntrospectReplyCell::new();
        (
            Self {
                cell: Some(ResidentIntrospectReplyCell {
                    state: Arc::clone(&cell.state),
                }),
            },
            ResidentIntrospectReplyWait { cell },
        )
    }

    /// Convert the accepted request into its stable caller-ingress terminal.
    #[must_use]
    pub fn into_reply_fence(mut self) -> ResidentIntrospectReplyFence {
        ResidentIntrospectReplyFence {
            cell: self
                .cell
                .take()
                .expect("unique reply producer owns its cell"),
            result: ResidentIntrospectResult::Undefined,
            armed: true,
        }
    }
}

impl Drop for ResidentIntrospectReplyAck {
    fn drop(&mut self) {
        if let Some(cell) = &self.cell {
            if let Some(waker) = cell.settle(ResidentIntrospectResult::Undefined) {
                waker.wake();
            }
        }
    }
}

impl std::fmt::Debug for ResidentIntrospectReplyAck {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResidentIntrospectReplyAck")
            .field("armed", &self.cell.is_some())
            .finish_non_exhaustive()
    }
}

pub struct ProcessLivenessAck {
    state: Option<std::sync::Arc<std::sync::Mutex<ProcessLivenessState>>>,
}

impl ProcessLivenessAck {
    /// Create one unique completion producer and its caller-side wait.
    #[must_use]
    pub fn channel() -> (Self, ProcessLivenessWait) {
        let state = std::sync::Arc::new(std::sync::Mutex::new(ProcessLivenessState::default()));
        (
            Self {
                state: Some(std::sync::Arc::clone(&state)),
            },
            ProcessLivenessWait { state },
        )
    }

    /// Convert the accepted request into its arrival reply fence.
    #[must_use]
    pub fn into_reply_fence(mut self) -> ProcessLivenessReplyFence {
        ProcessLivenessReplyFence {
            state: self
                .state
                .take()
                .expect("unique reply producer owns its state"),
            result: false,
            armed: true,
        }
    }
}

impl Drop for ProcessLivenessAck {
    fn drop(&mut self) {
        if let Some(state) = &self.state {
            if let Some(waker) = settle_process_liveness(state, false) {
                waker.wake();
            }
        }
    }
}

impl std::fmt::Debug for ProcessLivenessAck {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProcessLivenessAck")
            .field("armed", &self.state.is_some())
            .finish_non_exhaustive()
    }
}

pub struct ProcessSuspensionAck {
    state: Option<std::sync::Arc<std::sync::Mutex<ProcessSuspensionState>>>,
}

impl ProcessSuspensionAck {
    /// Create one unique completion producer and its caller-side wait.
    #[must_use]
    pub fn channel() -> (Self, ProcessSuspensionWait) {
        let state = std::sync::Arc::new(std::sync::Mutex::new(ProcessSuspensionState::default()));
        (
            Self {
                state: Some(std::sync::Arc::clone(&state)),
            },
            ProcessSuspensionWait { state },
        )
    }

    /// Convert the accepted request into its arrival reply fence.
    #[must_use]
    pub fn into_reply_fence(mut self) -> ProcessSuspensionReplyFence {
        ProcessSuspensionReplyFence {
            state: self
                .state
                .take()
                .expect("unique reply producer owns its state"),
            result: ProcessSuspensionResult::Cancelled,
            armed: true,
        }
    }
}

impl Drop for ProcessSuspensionAck {
    fn drop(&mut self) {
        if let Some(state) = &self.state {
            if let Some(waker) =
                settle_process_suspension(state, ProcessSuspensionResult::Cancelled)
            {
                waker.wake();
            }
        }
    }
}

impl std::fmt::Debug for ProcessSuspensionAck {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProcessSuspensionAck")
            .field("armed", &self.state.is_some())
            .finish_non_exhaustive()
    }
}
