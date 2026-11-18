//! Process-group host handoff owned by one selected VM.
//!
//! The concrete host lives above this crate. These carriers retain only the
//! process-independent group argument and completed notification recipe needed
//! at the scheduler boundary.

use tokio::sync::oneshot;

/// Publish one detached `pg` group argument after the caller's trap is durable.
#[doc(hidden)]
pub struct SelectedPgRequestProducer {
    sender: Option<oneshot::Sender<Option<dreamvm_term::OwnedTerm>>>,
}

/// Await the exact detached group argument selected for one `pg` request.
#[doc(hidden)]
pub struct SelectedPgRequestWait {
    receiver: oneshot::Receiver<Option<dreamvm_term::OwnedTerm>>,
}

impl SelectedPgRequestProducer {
    /// Reserve the one producer/wait pair before native trap admission.
    #[must_use]
    pub fn channel() -> (Self, SelectedPgRequestWait) {
        let (sender, receiver) = oneshot::channel();
        (
            Self {
                sender: Some(sender),
            },
            SelectedPgRequestWait { receiver },
        )
    }

    /// Publish the complete optional group owner exactly once.
    ///
    /// A closed receiver means the caller was cancelled after trap admission;
    /// the supplied owner is then retired by the failed send.
    ///
    /// # Errors
    ///
    /// Returns an opaque refusal if the producer is absent or its caller-side
    /// receiver has closed. The rejected group owner is retired exactly once.
    #[allow(
        clippy::result_unit_err,
        reason = "the completion protocol exposes only publication or caller cancellation"
    )]
    pub fn publish(mut self, group: Option<dreamvm_term::OwnedTerm>) -> Result<(), ()> {
        self.sender.take().ok_or(())?.send(group).map_err(drop)
    }
}

impl SelectedPgRequestWait {
    /// Wait for publication after the scheduler commits the selected effect.
    ///
    /// # Errors
    ///
    /// Returns an opaque refusal if the producer drops before publishing.
    #[allow(
        clippy::result_unit_err,
        reason = "the completion protocol exposes only publication or caller cancellation"
    )]
    pub async fn wait(self) -> Result<Option<dreamvm_term::OwnedTerm>, ()> {
        self.receiver.await.map_err(|_| ())
    }
}

/// One host notification compiled into a destination-independent term recipe.
#[doc(hidden)]
pub struct SelectedPgNotification {
    /// Exact local subscriber identity recorded by `pg:monitor*`.
    pub subscriber: dreamvm_term::Pid,
    /// Subscription identity used by `pg:demonitor/2`'s queued-event flush.
    pub reference: dreamvm_term::Ref,
    /// Complete `{Ref, join|leave, Group, Pids}` payload recipe.
    pub payload: dreamvm_etf::SelectedEtfTermBuildRecipe,
}

#[cfg(test)]
mod tests {
    use super::SelectedPgRequestProducer;

    #[tokio::test]
    async fn request_argument_is_published_once() {
        let (producer, wait) = SelectedPgRequestProducer::channel();
        producer
            .publish(Some(dreamvm_term::OwnedTerm::portable_atom(
                erly_symbols::Atom::known("group"),
            )))
            .expect("publish group");
        assert!(wait.wait().await.expect("receive group").is_some());
    }
}
