//! Owned request and completion for a native process entering interpreted BEAM.

pub use dreamvm_messaging::{ProcessApplyError, ProcessApplyResult, ProcessApplyTarget};
use dreamvm_term::OwnedTerm;
use tokio::sync::oneshot;

/// Owned arguments awaiting admission into the original process heap.
///
/// An encoded source must produce a proper list of the declared arity. The
/// scheduler seals it outside resident loans, then qualifies and projects that
/// list under the same original heap authority as independently owned terms.
/// Keeping the source Send-safe also permits native-only callers to retain it
/// until the runtime reports that interpreted execution is unavailable.
#[doc(hidden)]
pub enum ProcessApplyArguments {
    /// Independently owned arguments, never borrowed resident words.
    Owned(Vec<OwnedTerm>),
    /// One complete argument-list source, encoded by the destination runtime.
    Encoded {
        /// Expected proper-list length, checked before entering the callee.
        arity: usize,
        /// Original Rust value and its selected encoding implementation.
        source: dreamvm_nif::SelectedEncodeSource,
    },
    /// A caller-sealed recipe whose borrowed Rust source remains outside the VM.
    Prepared {
        /// Expected proper-list length, checked by the original heap installer.
        arity: usize,
        /// Inert custody of the exact owned roles and semantic recipe.
        recipe: Box<dreamvm_nif::SelectedEncodeRecipeTransfer>,
    },
}

impl std::fmt::Debug for ProcessApplyArguments {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Owned(values) => formatter.debug_tuple("Owned").field(values).finish(),
            Self::Encoded { arity, source } => formatter
                .debug_struct("Encoded")
                .field("arity", arity)
                .field("source", source)
                .finish(),
            Self::Prepared { arity, .. } => formatter
                .debug_struct("Prepared")
                .field("arity", arity)
                .finish_non_exhaustive(),
        }
    }
}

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
