use std::fmt;

use crate::cluster::{ClusterError, ReplyParseError, SessionError};
use crate::deps::erly_erldist::NodeDownReason;
use erly_etf::Term;

/// An error that occurred while querying a single peer during a fleet
/// operation.
///
/// Returned in [`FleetResult`](crate::cluster::fanout::FleetResult)'s `failures` field and
/// from single-answer aggregation
/// helpers (`whereis_anywhere`, `partition_view`).
///
/// Each variant preserves the typed source so callers can classify failures
/// programmatically (e.g. tell a transport timeout from a malformed reply or
/// a `{badrpc, Reason}` envelope) without string-matching on a flattened
/// message. The variants carry the cause; whether a given failure warrants a
/// retry is the caller's decision, since it depends on the operation and the
/// retained reason.
#[derive(Debug)]
pub enum FleetError {
    /// An error building the cluster RPC request (encode side, invalid
    /// argument, or spawn not negotiated).
    Cluster(ClusterError),
    /// A reply arrived but the parser rejected it (wrong shape, bad atom,
    /// encoding mismatch, etc.).
    BadReply {
        /// The underlying reply-parse error.
        reason: ReplyParseError,
    },
    /// The remote call returned `{badrpc, Reason}`.
    ///
    /// Carries the `Reason` term verbatim, preserving the OTP envelope.
    BadRpc(Term),
    /// The transport adapter returned an error (I/O failure, connection
    /// reset, etc.).
    ///
    /// Boxed because the adapter error type is open (the generic `A::Error`
    /// from `SessionError<E>` cannot be named in a non-generic `FleetError`).
    /// The source chain is preserved; callers can downcast to the concrete
    /// adapter error type when needed.
    Adapter(Box<dyn std::error::Error + Send + Sync + 'static>),
    /// The per-peer call timed out before a reply arrived.
    Timeout,
    /// The RPC state machine detected a disconnect mid-call (`Status::Unknown`
    /// on a pending id that should still be in flight).
    ///
    /// `reason` mirrors `SessionError::NodeDown`'s payload: the coarse cause
    /// captured from the `DistEvent::Closed` event that purged the pending
    /// entry (an OTP `nodedown_reason`), or `None` if no `Closed` was
    /// observed in the same poll batch.
    NodeDown {
        /// Captured dist-layer close reason, if any.
        reason: Option<NodeDownReason>,
    },
    /// The pool lost the peer's outcome: the peer was unavailable at
    /// dispatch (removed from the pool, or its registered worker's
    /// command channel was already closed), or the worker's reply channel
    /// disconnected before an outcome was returned.
    ///
    /// This is pool-level churn, distinct from [`FleetError::NodeDown`] (a
    /// dist-layer disconnect detected *during* an in-flight RPC, which may
    /// carry a `NodeDownReason`). A caller chasing `PeerGone` by tuning
    /// per-peer timeouts is chasing the wrong signal. Because these custody
    /// losses surface identically, this variant does not establish whether
    /// the per-peer closure ever ran. Mirrors
    /// `erly_dist::pool::blocking::FanOutError::PeerGone`.
    PeerGone {
        /// The peer whose outcome the pool lost.
        node: erly_symbols::NodeName,
    },
    /// The survey produced no successes and no failures: every named peer
    /// was skipped, or the pool was empty. Distinguishes "no survey was
    /// possible" from "the survey ran and everything failed."
    NoPeers,
}

impl fmt::Display for FleetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cluster(e) => write!(f, "cluster request error: {e}"),
            Self::BadReply { reason } => write!(f, "reply parse error: {reason}"),
            Self::BadRpc(term) => write!(f, "remote RPC error: {{badrpc, {term:?}}}"),
            Self::Adapter(e) => write!(f, "adapter error: {e}"),
            Self::Timeout => write!(f, "timeout waiting for RPC reply"),
            Self::NodeDown { reason: Some(r) } => {
                write!(f, "node down: pending RPC id became unknown ({r:?})")
            }
            Self::NodeDown { reason: None } => {
                write!(f, "node down: pending RPC id became unknown")
            }
            Self::PeerGone { node } => write!(
                f,
                "peer {node} was lost by the pool before its outcome was attributed"
            ),
            Self::NoPeers => write!(
                f,
                "survey produced no successes and no failures: every peer was skipped \
                 or the pool was empty"
            ),
        }
    }
}

impl std::error::Error for FleetError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Cluster(e) => Some(e),
            Self::BadReply { reason } => Some(reason),
            Self::Adapter(e) => Some(e.as_ref()),
            Self::BadRpc(_)
            | Self::Timeout
            | Self::NodeDown { .. }
            | Self::PeerGone { .. }
            | Self::NoPeers => None,
        }
    }
}

/// Translate a per-peer [`SessionError`] into the crate-level [`FleetError`]
/// type used in [`FleetResult::failures`] and the aggregation helpers.
///
/// Every typed source is preserved:
/// - `SessionError::Cluster(e)` -> `FleetError::Cluster(e)`
/// - `SessionError::BadReply { reason }` -> `FleetError::BadReply { reason }`
/// - `SessionError::BadRpc(term)` -> `FleetError::BadRpc(term)`
/// - `SessionError::Adapter(e)` -> `FleetError::Adapter(Box::new(e))`
/// - `SessionError::Timeout` -> `FleetError::Timeout`
/// - `SessionError::NodeDown` -> `FleetError::NodeDown`
pub(crate) fn session_error_to_fleet_error<E>(e: SessionError<E>) -> FleetError
where
    E: std::error::Error + Send + Sync + 'static,
{
    match e {
        SessionError::Cluster(c) => FleetError::Cluster(c),
        SessionError::BadReply { reason } => FleetError::BadReply { reason },
        SessionError::BadRpc(term) => FleetError::BadRpc(term),
        SessionError::Adapter(e) => FleetError::Adapter(Box::new(e)),
        SessionError::Timeout => FleetError::Timeout,
        SessionError::NodeDown { reason } => FleetError::NodeDown { reason },
    }
}
