//! One scheduler home's publication notice for work outside its run lanes.
//!
//! A producer rings only after its payload is visible. The owning scheduler
//! consumes the word before draining the corresponding work at slot entry.

#[cfg(not(loom))]
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(loom)]
use loom::sync::atomic::{AtomicBool, Ordering};

/// Pending external work for one physical scheduler.
///
/// The first production cut uses one shared notice for all external sources. A
/// clear notice therefore means every such source is empty or has already been
/// drained into scheduler-local work that the slot checks separately.
#[repr(align(64))]
#[derive(Debug)]
pub struct SchedulerDoorbell(AtomicBool);

impl Default for SchedulerDoorbell {
    fn default() -> Self {
        Self::new()
    }
}

impl SchedulerDoorbell {
    /// Create a quiet doorbell for one physical scheduler.
    #[cfg(not(loom))]
    #[must_use]
    pub const fn new() -> Self {
        Self(AtomicBool::new(false))
    }

    /// Create a quiet doorbell for one physical scheduler.
    #[cfg(loom)]
    #[must_use]
    pub fn new() -> Self {
        Self(AtomicBool::new(false))
    }

    /// Publish a notice after publishing the work it describes.
    pub fn ring(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// Observe pending work at a running process's budget boundary.
    #[must_use]
    pub fn has_pending(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    /// Synonym for `has_pending`.
    #[must_use]
    pub fn is_pending(&self) -> bool {
        self.has_pending()
    }

    /// Claim the published notices for one ordinary slot-head drain.
    #[inline]
    #[must_use]
    pub fn take(&self) -> bool {
        #[cfg(not(loom))]
        if !self.0.load(Ordering::Acquire) {
            return false;
        }
        self.0.swap(false, Ordering::Acquire)
    }
}
