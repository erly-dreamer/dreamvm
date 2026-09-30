//! Unique remote group-leader admission receipt across scheduler homes.

use tokio::sync::oneshot;

/// Unique completion producer retained by one uninstalled group control.
///
/// Dropping this producer retires a best-effort control. It wakes the exact
/// caller without inventing a failed group-leader result, since OTP returns
/// `true` for an unavailable remote destination.
#[derive(Debug)]
#[must_use = "a group control admission must complete or retire"]
pub struct GroupLeaderAdmissionAck(Option<oneshot::Sender<()>>);

/// Caller-side wait owned by the issuing process's native trap holder.
pub struct GroupLeaderAdmissionWait(oneshot::Receiver<()>);

impl GroupLeaderAdmissionAck {
    /// Prepare the unique producer and receiver before trap admission.
    #[must_use]
    pub fn channel() -> (Self, GroupLeaderAdmissionWait) {
        let (sender, receiver) = oneshot::channel();
        (Self(Some(sender)), GroupLeaderAdmissionWait(receiver))
    }

    /// Whether the issuing trap retired before control installation.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.as_ref().is_none_or(oneshot::Sender::is_closed)
    }

    /// Publish completion after frame installation or a settled missing peer.
    pub fn complete(mut self) {
        if let Some(sender) = self.0.take() {
            let _ = sender.send(());
        }
    }
}

impl std::future::Future for GroupLeaderAdmissionWait {
    type Output = ();

    fn poll(
        self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<()> {
        match std::pin::Pin::new(&mut self.get_mut().0).poll(context) {
            std::task::Poll::Ready(_) => std::task::Poll::Ready(()),
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}
