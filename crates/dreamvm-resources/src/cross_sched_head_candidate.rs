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
        self.prefix.next()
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
