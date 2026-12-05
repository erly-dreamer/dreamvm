use crate::deps::erly_dist_pool_blocking::SkipReason;
use erly_symbols::NodeName;

use crate::cluster::fanout::error::FleetError;

/// Collected outcome of a fleet-wide operation.
///
/// The peer set is partitioned into three disjoint buckets:
///
/// - `successes`: peers that returned a value.
/// - `failures`: peers whose call did not produce a value: an error
///   during the call (timeout, adapter error, cluster decode failure,
///   `NodeDown`), a pool-level loss before a result could be attributed
///   ([`FleetError::PeerGone`]), or a worker whose command channel was
///   full at dispatch time (reported as [`FleetError::Timeout`] before
///   the closure ran).
/// - `skipped`: peers the survey did not dispatch to, each paired with the
///   [`SkipReason`] the pool reported (`Connecting` / `Reconnecting` /
///   `Failed` / `Removed`); the closure was never invoked for them. When
///   the pool is configured with `fan_out_wait_connecting` enabled, a
///   peer that is still `Connecting` is waited on and dispatched only if
///   it reaches `Up` within the survey budget; one that stays
///   `Connecting` is reported here.
///
/// Distinct outcomes for distinct causes.
#[derive(Debug)]
pub struct FleetResult<T> {
    /// Peers for which the operation returned a value, sorted by
    /// [`NodeName`] (the pool collects results in lexicographic node
    /// order, not contact order).
    pub successes: Vec<(NodeName, T)>,
    /// Peers for which the operation returned an error.
    pub failures: Vec<(NodeName, FleetError)>,
    /// Peers that were not dispatched to, each paired with the
    /// [`SkipReason`] the pool reported.
    pub skipped: Vec<(NodeName, SkipReason)>,
}

impl<T> FleetResult<T> {
    /// Returns `true` when at least one peer succeeded and no peers failed or
    /// were skipped. Vacuously-empty results (zero peers) are not complete.
    pub fn is_complete(&self) -> bool {
        !self.successes.is_empty() && self.failures.is_empty() && self.skipped.is_empty()
    }

    /// Number of peers that returned a value.
    pub fn success_count(&self) -> usize {
        self.successes.len()
    }

    /// Number of peers that returned an error.
    pub fn failure_count(&self) -> usize {
        self.failures.len()
    }
}
