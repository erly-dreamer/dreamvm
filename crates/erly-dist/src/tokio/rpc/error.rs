//! Error types for the async RPC driver.

use std::time::Duration;

/// Why an [`AsyncRpcDriver::step`](crate::tokio::rpc::AsyncRpcDriver::step) call
/// returned something other than [`StepResult::Continue`](crate::tokio::rpc::StepResult::Continue).
///
/// The async path does not fold this into [`StepResult`](crate::tokio::rpc::StepResult) directly; instead,
/// `StepResult::Closed` and `StepResult::AdapterError` carry the typed reason
/// so callers can match without going through an extra wrapping layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClosedReason {
    /// The driver shut down cleanly: either the host called
    /// [`AsyncRpcDriver::shutdown`](crate::tokio::rpc::AsyncRpcDriver::shutdown)
    /// or the shared
    /// [`drive_loop`](crate::tokio::rpc::drive_loop) processed a
    /// [`DriverCmd::Shutdown`](crate::tokio::rpc::DriverCmd::Shutdown)
    /// command. Not a peer transport close; that surfaces as
    /// [`ClosedReason::ConnectionClosed`](Self::ConnectionClosed) instead.
    Graceful,
    /// OTP net tick timeout: no tick received within `net_ticktime * 4`.
    NetTickTimeout,
    /// Connection closed by the operating system or remote peer reset.
    ConnectionClosed,
    /// Failed to send a net tick on the connection.
    SendNetTickFailed,
}

impl From<crate::NodeDownReason> for ClosedReason {
    fn from(r: crate::NodeDownReason) -> Self {
        use crate::NodeDownReason;
        match r {
            NodeDownReason::ConnectionClosed => ClosedReason::ConnectionClosed,
            NodeDownReason::NetTickTimeout => ClosedReason::NetTickTimeout,
            NodeDownReason::SendNetTickFailed { .. } => ClosedReason::SendNetTickFailed,
        }
    }
}

/// Why [`AsyncClient::try_rpc_cast`](crate::tokio::rpc::AsyncClient::try_rpc_cast)
/// could not queue a legacy `rpc:cast`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TryRpcCastError {
    /// The bounded driver command queue has no available capacity.
    #[error("rpc cast queue is full during {label}")]
    QueueFull {
        /// Diagnostic label from the RPC envelope.
        label: &'static str,
    },
    /// The driver task has ended and its command queue is closed.
    #[error("rpc driver is gone during {label}")]
    DriverGone {
        /// Diagnostic label from the RPC envelope.
        label: &'static str,
    },
}

/// Errors from an [`AsyncClient`](crate::tokio::rpc::AsyncClient) or
/// [`drive_loop`](crate::tokio::rpc::drive_loop) that prevent an RPC from completing.
///
/// Generic over the adapter's error type `E` so typed adapter errors are
/// preserved (not stringified) for the caller to map into its own error
/// type.
///
/// The `label` carried by [`Timeout`](DriveError::Timeout),
/// [`NodeDown`](DriveError::NodeDown), [`DriverGone`](DriveError::DriverGone),
/// and [`SpawnNotNegotiated`](DriveError::SpawnNotNegotiated) is a diagnostic
/// call label. For `run_rpc` it comes from the
/// [`RpcEnvelope`](crate::rpc::RpcEnvelope) (for example `"net_adm:ping"`); for
/// the erpc family it is the fixed verb name (`"erpc_call"` / `"erpc_cast"`).
/// A wrapping error type's `From<DriveError<_>>` impl can name the call that
/// failed instead of falling back to a generic string.
/// [`Adapter`](DriveError::Adapter) carries the typed transport source
/// instead of a label.
#[derive(Debug, thiserror::Error)]
pub enum DriveError<E: std::error::Error + 'static> {
    /// The per-call timeout elapsed before the reply arrived.
    #[error("rpc {label} timed out after {timeout:?}")]
    Timeout {
        /// The diagnostic call label from the envelope.
        label: &'static str,
        /// The elapsed per-call deadline.
        timeout: Duration,
    },
    /// The peer node went down before the RPC completed.
    #[error("peer node went down during {label}: {reason:?}")]
    NodeDown {
        /// The diagnostic call label from the envelope.
        label: &'static str,
        /// The resolved OTP nodedown reason.
        reason: ClosedReason,
    },
    /// The underlying adapter returned an error.
    #[error("adapter error")]
    Adapter(#[source] E),
    /// The driver task ended unexpectedly (panic or explicit shutdown) while
    /// this call was in flight.
    #[error("driver task ended unexpectedly during {label}")]
    DriverGone {
        /// The diagnostic call label from the envelope.
        label: &'static str,
    },
    /// An erpc entry point was invoked against an [`Rpc`](crate::rpc::Rpc)
    /// constructed with `spawn_negotiated = false`. erpc requires
    /// `DFLAG_SPAWN` to have been negotiated at the underlying distribution
    /// handshake; construct the [`Rpc`](crate::rpc::Rpc) via `Rpc::new(local, true)` only when
    /// the adapter's `negotiated_flags().contains(DFlag::Spawn)`.
    ///
    /// Surfaces from [`AsyncClient::erpc_call`](crate::tokio::rpc::AsyncClient::erpc_call)
    /// and [`AsyncClient::erpc_cast`](crate::tokio::rpc::AsyncClient::erpc_cast). The
    /// driver fires the per-call waker with
    /// [`CallOutcome::SpawnNotNegotiated`](crate::tokio::rpc::CallOutcome::SpawnNotNegotiated)
    /// immediately, without putting any message on the wire.
    #[error("erpc {label} requires DFLAG_SPAWN; Rpc was built spawn_negotiated=false")]
    SpawnNotNegotiated {
        /// The diagnostic call label (the erpc verb, e.g. `"erpc_call"`).
        label: &'static str,
    },
}
