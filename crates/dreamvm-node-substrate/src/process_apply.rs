//! Owned request and completion for a native process entering interpreted BEAM.

use dreamvm_term::OwnedTerm;
use erly_symbols::Atom;
use tokio::sync::oneshot;

/// Why a process-owned BEAM application did not return normally.
#[derive(Debug)]
pub enum ProcessApplyError {
    /// The process or VM closed before the operation completed.
    Closed,
    /// The target module or exported function is unavailable.
    Unavailable,
    /// Arguments cannot be installed into the applying VM.
    Arguments,
    /// Original process storage could not admit this operation.
    Resources,
    /// A caught BEAM exception preserves its exact class, reason and stack.
    Exception {
        /// The BEAM exception class.
        class: Atom,
        /// The exception's original reason.
        reason: OwnedTerm,
        /// The exception's BEAM stacktrace.
        stacktrace: OwnedTerm,
    },
}

impl std::fmt::Display for ProcessApplyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed => formatter.write_str("applying process closed"),
            Self::Unavailable => formatter.write_str("BEAM target unavailable"),
            Self::Arguments => formatter.write_str("BEAM arguments rejected"),
            Self::Resources => formatter.write_str("process apply storage unavailable"),
            Self::Exception { class, .. } => write!(formatter, "BEAM {class:?} exception"),
        }
    }
}

impl std::error::Error for ProcessApplyError {}

/// A destination-owned result, independent of the applying resident heap.
#[doc(hidden)]
pub type ProcessApplyResult = Result<OwnedTerm, ProcessApplyError>;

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

/// Owned inputs for one same-process application. The scheduler retains these
/// through source-preserving admission refusal, then parks the original host.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessApplyTarget {
    /// A loaded exported function.
    Mfa {
        /// Module containing the exported function.
        module: Atom,
        /// Exported function to enter.
        function: Atom,
    },
    /// The original owned fun, interpreted by ordinary `erlang:apply/2`.
    Fun(OwnedTerm),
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
    pub arguments: Vec<OwnedTerm>,
    /// Whether an exception resumes the original Rust continuation.
    pub caught: bool,
    /// Original single-use completion.
    pub ack: ProcessApplyAck,
}
