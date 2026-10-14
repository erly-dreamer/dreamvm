//! Private owning candidate: retain a consumed-prefix iterator under the channel mutex.
use super::{OwnedBatchDrain, OwnedBatchQueue, PreparedOwnedBatch};

pub(super) struct ChannelQueue<T> {
    prefix: OwnedBatchDrain<T>,
    pending: OwnedBatchQueue<T>,
}

impl<T> ChannelQueue<T> {
    pub(super) fn new() -> Self {
        Self {
            prefix: OwnedBatchDrain::empty(),
            pending: OwnedBatchQueue::new(),
        }
    }
    pub(super) fn push(&mut self, entry: T) {
        self.pending.push(entry);
    }
    pub(super) fn commit_prepared(&mut self, batch: PreparedOwnedBatch<T>) {
        self.pending.commit_prepared(batch);
    }
    pub(super) fn take_front(&mut self) -> Option<T> {
        if self.prefix.is_empty() {
            self.prefix = self.pending.drain();
        }
        let front = self.prefix.next();
        if self.prefix.is_empty() {
            // Preserve ordinary burst storage reuse when no producer has
            // appended a newer segment. This moves only exhausted storage.
            let exhausted = std::mem::replace(&mut self.prefix, OwnedBatchDrain::empty());
            if let Err(exhausted) = self.pending.restore_front(exhausted) {
                self.prefix = exhausted;
            }
        }
        front
    }
    pub(super) fn restore_entry_front(&mut self, entry: T) -> Result<(), T> {
        self.prefix.restore_front(entry)
    }
    pub(super) fn len(&self) -> usize {
        self.prefix.len().saturating_add(self.pending.len())
    }
    pub(super) fn drain(&mut self) -> ChannelDrain<T> {
        ChannelDrain {
            prefix: std::mem::replace(&mut self.prefix, OwnedBatchDrain::empty()),
            suffix: self.pending.drain(),
        }
    }
}

/// Allocation-free FIFO custody withdrawn from one channel.
#[doc(hidden)]
#[must_use = "a channel drain must be consumed or explicitly dropped"]
pub struct ChannelDrain<T> {
    prefix: OwnedBatchDrain<T>,
    suffix: OwnedBatchDrain<T>,
}
impl<T> ChannelDrain<T> {
    pub(super) fn empty() -> Self {
        Self {
            prefix: OwnedBatchDrain::empty(),
            suffix: OwnedBatchDrain::empty(),
        }
    }
    /// Number of entries not yet consumed.
    #[must_use]
    pub fn len(&self) -> usize {
        self.prefix.len().saturating_add(self.suffix.len())
    }
    /// Whether no entry remains.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.prefix.is_empty() && self.suffix.is_empty()
    }
    /// Restore a refused entry ahead of the untouched suffix without allocation.
    ///
    /// # Errors
    /// Returns the unchanged entry if an earlier restored head remains.
    pub fn restore_front(&mut self, entry: T) -> Result<(), T> {
        self.prefix.restore_front(entry)
    }
}
impl<T> Iterator for ChannelDrain<T> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        self.prefix.next().or_else(|| self.suffix.next())
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.len();
        (len, Some(len))
    }
}
impl<T> ExactSizeIterator for ChannelDrain<T> {}
impl<T> std::iter::FusedIterator for ChannelDrain<T> {}

#[cfg(test)]
mod tests {
    use super::super::*;

    #[test]
    fn retained_prefix_precedes_mixed_appends_and_restored_heads() {
        let (sender, receiver) = Channel::new();
        sender.send(0);
        sender
            .commit_prepared(PreparedOwnedBatch::try_from_vec(vec![1, 2]).unwrap())
            .unwrap_or_else(|_| panic!("open receiver"));
        sender.send(3);
        assert_eq!(receiver.take_front(), Some(0));
        sender
            .commit_prepared(PreparedOwnedBatch::try_from_vec(vec![4, 5]).unwrap())
            .unwrap_or_else(|_| panic!("open receiver"));
        sender.send(6);
        for _ in 0..3 {
            let refused = receiver.take_front().unwrap();
            assert_eq!(refused, 1);
            receiver.restore_front(refused);
        }
        let mut drain = receiver.drain_owned();
        assert_eq!(drain.len(), 6);
        assert_eq!(drain.next(), Some(1));
        drain.restore_front(1).unwrap();
        assert_eq!(drain.len(), 6);
        for expected in 1..=6 {
            assert_eq!(drain.next(), Some(expected));
            assert_eq!(drain.len(), 6 - expected);
        }
        assert_eq!(drain.next(), None);
        assert_eq!(drain.next(), None);
        assert!(receiver.is_empty());
        sender.send(7);
        assert_eq!(receiver.take_front(), Some(7));
        assert!(receiver.is_empty());
    }

    #[test]
    fn completed_ordinary_burst_reuses_its_backing() {
        let (sender, receiver) = Channel::<u64>::new();
        sender.send(1);
        let before = sender.0.queue.lock().unwrap().pending.current.as_ptr();
        assert_eq!(receiver.take_front(), Some(1));
        sender.send(2);
        let after = sender.0.queue.lock().unwrap().pending.current.as_ptr();
        assert_eq!(before, after);
        assert_eq!(receiver.take_front(), Some(2));
    }

    #[test]
    fn closing_partial_prefix_retires_both_drains_outside_the_mutex() {
        struct Probe {
            index: usize,
            sender: Sender<Probe>,
            retired: Arc<Mutex<Vec<usize>>>,
        }
        impl Drop for Probe {
            fn drop(&mut self) {
                assert!(
                    self.sender.0.queue.try_lock().is_ok(),
                    "payload retirement reenters channel"
                );
                self.retired.lock().unwrap().push(self.index);
            }
        }
        let retired = Arc::new(Mutex::new(Vec::new()));
        let (sender, receiver) = Channel::new();
        for index in 0..3 {
            sender.send(Probe {
                index,
                sender: sender.clone(),
                retired: Arc::clone(&retired),
            });
        }
        drop(receiver.take_front());
        for index in 3..6 {
            sender.send(Probe {
                index,
                sender: sender.clone(),
                retired: Arc::clone(&retired),
            });
        }
        drop(receiver.close_and_drain_owned());
        assert_eq!(*retired.lock().unwrap(), vec![0, 1, 2, 3, 4, 5]);
        assert!(receiver.is_empty());
        assert!(
            sender
                .commit_prepared(PreparedOwnedBatch::try_with_capacity(0).unwrap())
                .is_err()
        );
    }
}
