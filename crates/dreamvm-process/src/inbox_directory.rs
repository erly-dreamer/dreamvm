//! Cross-scheduler process-addressing diagnostics.
//!
//! Production delivery resolves and pins the exact generation through
//! [`crate::PidDirectory`]. [`InboxDirectory`] is the read-only assembly and
//! diagnostic facade over the same sixteen publication shards as
//! [`crate::LiveSet`], so fresh publication and close change route and liveness
//! under one exact-PID lock.
//!
//! A single-scheduler VM does not construct this facade. Its shared directory
//! cells therefore retain no producer routes.

use std::sync::Arc;

use crate::live_set::SharedLiveSet;

/// The read-only cross-scheduler route view for one VM publication domain.
///
/// The joined [`crate::PidDirectory`] constructs this facade from its existing
/// live-set handle. The facade is read-only: lifecycle and route transitions
/// remain operations on the joined authority.
pub struct InboxDirectory {
    live_set: SharedLiveSet,
}

impl InboxDirectory {
    /// Construct the read facade after its joined PID directory enables routes.
    pub(crate) fn new(live_set: SharedLiveSet) -> Self {
        Self { live_set }
    }

    /// Compile-time ownership contract for cross-scheduler inbox addressing.
    pub(crate) fn assert_detached_root_contract(&self) {
        let Self { live_set } = self;
        let _: &SharedLiveSet = live_set;
        let _: fn(&crate::live_set::LiveSet) = crate::live_set::LiveSet::assert_gc_field_contract;
    }

    pub(crate) fn shares_live_set(&self, live_set: &SharedLiveSet) -> bool {
        Arc::ptr_eq(&self.live_set, live_set)
    }

    /// `true` when the aggregate route count is zero.
    ///
    /// This count is diagnostic. Lookup always consults the exact shard and
    /// never treats the count as a publication barrier.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live_set.route_len() == 0
    }

    /// Total live producer routes (diagnostics and tests).
    pub fn len(&self) -> usize {
        self.live_set.route_len()
    }
}

impl std::fmt::Debug for InboxDirectory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InboxDirectory")
            .field("entries", &self.len())
            .field("shards", &crate::LiveSet::NUM_SHARDS)
            .finish()
    }
}
