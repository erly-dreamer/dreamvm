//! One scheduler home's publication notice for work outside its run lanes.
//!
//! A producer rings only after its payload is visible. The owning scheduler
//! consumes the word before draining the corresponding work at slot entry.

use std::sync::atomic::{AtomicU64, Ordering};

/// Pending external work for one physical scheduler.
///
/// The first production cut uses one shared bit for all external sources. A
/// clean word therefore means every such source is empty or has already been
/// drained into scheduler-local work that the slot checks separately.
#[derive(Debug, Default)]
pub struct SchedulerDoorbell(AtomicU64);

impl SchedulerDoorbell {
    /// External work has become visible to the owning scheduler.
    pub const EXTERNAL: u64 = 1;

    /// Create a quiet doorbell for one physical scheduler.
    #[must_use]
    pub const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    /// Publish a notice after publishing the work it describes.
    pub fn ring(&self, bits: u64) {
        debug_assert_ne!(bits, 0);
        self.0.fetch_or(bits, Ordering::Release);
    }

    /// Observe pending work at a running process's budget boundary.
    #[must_use]
    pub fn has_pending(&self) -> bool {
        self.0.load(Ordering::Acquire) != 0
    }

    /// Claim the published notices for one ordinary slot-head drain.
    #[must_use]
    pub fn take(&self) -> u64 {
        self.0.swap(0, Ordering::Acquire)
    }
}
