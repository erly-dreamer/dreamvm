use erly_dist_pool_blocking::SkipReason;
use erly_symbols::NodeName;

use crate::error::FleetError;

/// Collected outcome of a fleet-wide operation.
///
/// The peer set is partitioned into three disjoint buckets:
///
/// - `successes`: peers that returned a value.
/// - `failures`: peers that returned an error during the call (timeout,
///   adapter error, cluster decode failure, `NodeDown`).
/// - `skipped`: peers that were not in `Up` state at survey start; the
///   closure was never invoked for them. Each is paired with the
///   [`SkipReason`] the pool reported (`Connecting` / `Reconnecting` /
///   `Failed` / `Removed`), so a consumer can tell a peer still dialing in
///   from one that has exhausted its reconnect budget.
///
/// Distinct outcomes for distinct causes.
#[derive(Debug)]
pub struct FleetResult<T> {
    /// Peers for which the operation returned a value, in the order they
    /// were contacted.
    pub successes: Vec<(NodeName, T)>,
    /// Peers for which the operation returned an error.
    pub failures: Vec<(NodeName, FleetError)>,
    /// Peers that were not in `Up` state at survey start, each paired with
    /// the [`SkipReason`] the pool reported.
    pub skipped: Vec<(NodeName, SkipReason)>,
}

impl<T> FleetResult<T> {
    /// Returns `true` when at least one peer was contacted AND every contacted
    /// peer returned a value. Vacuously-empty results (zero peers) are not
    /// complete -- "every registered peer was contacted" is false when zero
    /// peers were in scope.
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
