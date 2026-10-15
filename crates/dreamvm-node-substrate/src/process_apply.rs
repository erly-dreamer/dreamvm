//! Owned request and completion for a native process entering interpreted BEAM.

pub use dreamvm_messaging::{
    ProcessApplyArguments, ProcessApplyError, ProcessApplyResult, ProcessApplyTarget,
};
use tokio::sync::oneshot;

/// One completion producer. Closing it wakes the original Rust continuation.
#[doc(hidden)]
#[derive(Debug)]
pub struct ProcessApplyAck(oneshot::Sender<ProcessApplyResult>);

impl ProcessApplyAck {
    /// Create the one producer and its original receiver.
    #[doc(hidden)]
    pub fn channel() -> (Self, oneshot::Receiver<ProcessApplyResult>) {
        let (sender, receiver) = oneshot::channel();
        (Self(sender), receiver)
    }

    /// Publish a terminal after resident and heap loans have ended.
    #[doc(hidden)]
    pub fn complete(self, result: ProcessApplyResult) {
        if let Err(result) = self.0.send(result)
            && let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(result)))
            && let Err(replacement) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
        {
            std::mem::forget(replacement);
        }
    }
}

/// One owned application and its original completion.
#[doc(hidden)]
#[derive(Debug)]
pub struct ProcessApplyRequest {
    /// A nonwrapping context operation identity, including cancellation.
    pub generation: u64,
    /// Target qualified by the ordinary interpreter under the original pid.
    pub target: ProcessApplyTarget,
    /// Independently owned arguments, never borrowed resident words.
    pub arguments: ProcessApplyArguments,
    /// Whether an exception resumes the original Rust continuation.
    pub caught: bool,
    /// Original single-use completion.
    pub ack: ProcessApplyAck,
}
