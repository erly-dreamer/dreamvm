use rizer_symbols::NodeName;

use crate::error::FleetError;

/// Collected outcome of a fleet-wide operation.
///
/// The peer set is partitioned into three disjoint buckets:
///
/// - `successes`: peers that returned a value.
/// - `failures`: peers that returned an error during the call (timeout,
///   adapter error, cluster decode failure, `NodeDown`).
/// - `skipped`: peers that were not in `Up` state at survey start; the
///   closure was never invoked for them.
///
/// Distinct outcomes for distinct causes.
#[derive(Debug)]
pub struct FleetResult<T> {
    /// Peers for which the operation returned a value, in the order they
    /// were contacted.
    pub successes: Vec<(NodeName, T)>,
    /// Peers for which the operation returned an error.
    pub failures: Vec<(NodeName, FleetError)>,
    /// Peers that were not in `Up` state at survey start.
    pub skipped: Vec<NodeName>,
}

impl<T> FleetResult<T> {
    /// Returns `true` when `failures` and `skipped` are both empty --
    /// every registered peer was contacted and returned a value.
    pub fn is_complete(&self) -> bool {
        self.failures.is_empty() && self.skipped.is_empty()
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
