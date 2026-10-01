//! Transport for an admitted socket writer's file-resource duplication.

use std::os::fd::OwnedFd;

use dreamvm_term::{Pid, ResourceRef};
use tokio::sync::oneshot;

use crate::native_trap::{BlockingSubmitError, BlockingTask};
use crate::{CancelOnDrop, CancelToken};

/// Failure of the actual file resource's worker-side duplication.
#[derive(Debug)]
pub enum SelectedSendfileDuplicationFailure {
    /// The retained resource is not the file provider's resource.
    InvalidResource,
    /// The caller is not the file's controlling process.
    NotController,
    /// The host rejected duplication, including a closed source.
    Host(std::io::Error),
    /// The admitted writer retired before duplication completed.
    Cancelled,
}

/// Plain worker result, without a resident word or socket authority.
pub type SelectedSendfileDuplicationResult = Result<OwnedFd, SelectedSendfileDuplicationFailure>;

type Submission = Result<BlockingTask<SelectedSendfileDuplicationResult>, BlockingSubmitError>;

/// Exact source and completion producer selected after socket writer admission.
pub struct SelectedSendfileDuplicationRequest {
    /// Actual file resource retained until the worker finishes.
    pub source: ResourceRef,
    /// Exact controlling identity of the issuing process.
    pub caller: Pid,
    /// Cancellation shared with the issuing trap.
    pub cancel: CancelToken,
    completion: oneshot::Sender<Submission>,
}

impl SelectedSendfileDuplicationRequest {
    /// Prepare transport after reserving the actual socket writer.
    pub fn channel(source: ResourceRef, caller: Pid) -> (Self, SelectedSendfileDuplicationWait) {
        let (completion, receiver) = oneshot::channel();
        let cancel = CancelToken::new();
        let guard = CancelOnDrop::new(cancel.clone());
        (
            Self {
                source,
                caller,
                cancel,
                completion,
            },
            SelectedSendfileDuplicationWait {
                receiver,
                _guard: guard,
            },
        )
    }

    /// Separate the worker inputs from the unique completion producer.
    pub fn into_parts(
        self,
    ) -> (
        ResourceRef,
        Pid,
        CancelToken,
        SelectedSendfileDuplicationAck,
    ) {
        (
            self.source,
            self.caller,
            self.cancel,
            SelectedSendfileDuplicationAck(self.completion),
        )
    }
}

/// Unique publisher of the bounded worker admission result.
pub struct SelectedSendfileDuplicationAck(oneshot::Sender<Submission>);

impl SelectedSendfileDuplicationAck {
    /// Publish the admitted task, or retire it if the issuing trap disappeared.
    pub fn complete(self, submission: Submission) {
        let _ = self.0.send(submission);
    }
}

/// Issuing trap's cancellation owner and worker-result receiver.
pub struct SelectedSendfileDuplicationWait {
    receiver: oneshot::Receiver<Submission>,
    _guard: CancelOnDrop,
}

impl SelectedSendfileDuplicationWait {
    /// Await admission and the actual worker result.
    ///
    /// `Ok(None)` means the producer retired without a result. Rejected or
    /// abandoned results retain their descriptor until ordinary Rust drop.
    ///
    /// # Errors
    ///
    /// Returns the existing bounded-worker admission failure.
    pub async fn wait(
        self,
    ) -> Result<Option<SelectedSendfileDuplicationResult>, BlockingSubmitError> {
        let Ok(submission) = self.receiver.await else {
            return Ok(None);
        };
        Ok(submission?.await)
    }
}
