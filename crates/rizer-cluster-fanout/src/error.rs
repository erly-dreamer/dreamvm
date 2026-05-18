use std::fmt;

use rizer_cluster::SessionError;

/// An error that occurred while querying a single peer during a fleet
/// operation.
///
/// Returned in [`FleetResult::failures`] and from single-answer aggregation
/// helpers (`whereis_anywhere`, `partition_view`).
#[derive(Debug, Clone)]
pub enum FleetError {
    /// A cluster-protocol error: failed request encoding, bad reply shape,
    /// `{badrpc, Reason}`, or `NodeDown`. Carries a short context string.
    Cluster(String),
    /// The transport adapter returned an error (I/O failure, connection
    /// reset, etc.).
    Adapter(String),
    /// The per-peer call timed out before a reply arrived.
    Timeout,
    /// The pool had zero peers in `Up` state at survey start. Distinguishes
    /// "no survey was possible" from "the survey ran and everything failed."
    NoPeers,
}

impl fmt::Display for FleetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cluster(s) => write!(f, "cluster error: {s}"),
            Self::Adapter(s) => write!(f, "adapter error: {s}"),
            Self::Timeout => write!(f, "timeout waiting for RPC reply"),
            Self::NoPeers => write!(f, "no peers in Up state at survey start"),
        }
    }
}

impl std::error::Error for FleetError {}

/// Translate a per-peer [`SessionError`] into the crate-level [`FleetError`]
/// type used in [`FleetResult::failures`] and the aggregation helpers.
pub(crate) fn session_error_to_fleet_error<E: fmt::Display>(e: SessionError<E>) -> FleetError {
    match e {
        SessionError::Adapter(e) => FleetError::Adapter(e.to_string()),
        SessionError::Timeout => FleetError::Timeout,
        SessionError::Cluster(c) => FleetError::Cluster(c.to_string()),
        SessionError::BadReply { reason } => FleetError::Cluster(reason.to_string()),
        SessionError::BadRpc(term) => FleetError::Cluster(format!("{{badrpc, {term:?}}}")),
        SessionError::NodeDown => {
            FleetError::Cluster("node down: pending RPC id became unknown".to_owned())
        }
    }
}
