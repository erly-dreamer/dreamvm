//! Accounting for messages handed from a process inbox to a native body.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Shared count of messages waiting in a native process-home bridge.
///
/// The process table retains one clone for introspection and queue-limit
/// enforcement. A bridge wraps each forwarded value with [`PendingMessage`];
/// the count falls when the process body receives the value or when teardown
/// drops it from the channel.
#[derive(Clone, Debug, Default)]
pub struct PendingMessageTracker(Arc<AtomicUsize>);

impl PendingMessageTracker {
    /// Compile-time ownership contract for native-bridge accounting.
    #[allow(
        dead_code,
        reason = "This exhaustive ownership contract is checked by compilation, not execution."
    )]
    pub(crate) fn assert_gc_field_contract(&self) {
        let Self(count) = self;
        let _: &Arc<AtomicUsize> = count;
    }

    /// Create an empty tracker for one process generation.
    pub fn new() -> Self {
        Self::default()
    }

    /// Admit a value to the native bridge and retain its accounting until the
    /// returned envelope is consumed or dropped.
    pub fn track<T>(&self, value: T) -> PendingMessage<T> {
        self.0.fetch_add(1, Ordering::Release);
        PendingMessage {
            value: Some(value),
            tracker: self.clone(),
        }
    }

    /// Current native-bridge backlog for this process generation.
    pub fn len(&self) -> usize {
        self.0.load(Ordering::Acquire)
    }

    /// Whether no forwarded message is waiting for the process body.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn complete_one(&self) {
        let previous = self.0.fetch_sub(1, Ordering::AcqRel);
        debug_assert!(previous > 0, "pending-message accounting underflow");
    }
}

/// A native-bridge message whose lifetime keeps the process's pending count.
pub struct PendingMessage<T> {
    value: Option<T>,
    tracker: PendingMessageTracker,
}

impl<T> PendingMessage<T> {
    /// Mark the message received by the native body and return its value.
    ///
    /// # Panics
    ///
    /// Never in practice: `value` is `Some` from construction in
    /// [`PendingMessageTracker::track`] and this method consumes `self` by
    /// value, so there is no way to observe a `PendingMessage` whose value
    /// was already taken.
    pub fn into_inner(mut self) -> T {
        let value = self
            .value
            .take()
            .expect("a pending message can only be consumed once");
        self.tracker.complete_one();
        value
    }
}

impl<T> Drop for PendingMessage<T> {
    fn drop(&mut self) {
        if self.value.is_some() {
            self.tracker.complete_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PendingMessageTracker;

    #[test]
    fn envelope_tracks_receive_and_channel_drop() {
        let tracker = PendingMessageTracker::new();
        let received = tracker.track(1);
        let abandoned = tracker.track(2);
        assert_eq!(tracker.len(), 2);

        assert_eq!(received.into_inner(), 1);
        assert_eq!(tracker.len(), 1);
        drop(abandoned);
        assert!(tracker.is_empty());
    }
}
