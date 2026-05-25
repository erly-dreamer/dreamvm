//! Error types for the async RPC driver.

use std::time::Duration;

/// Why an [`AsyncRpcDriver::step`](crate::AsyncRpcDriver::step) call
/// returned something other than [`StepResult::Continue`].
///
/// The async path does not fold this into [`StepResult`] directly; instead,
/// `StepResult::Closed` and `StepResult::AdapterError` carry the typed reason
/// so callers can match without going through an extra wrapping layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClosedReason {
    /// The peer closed the connection gracefully (FIN / clean EOF).
    Graceful,
    /// OTP net tick timeout: no tick received within `net_ticktime * 4`.
    NetTickTimeout,
    /// Connection closed by the operating system or remote peer reset.
    ConnectionClosed,
    /// Failed to send a net tick on the connection.
    SendNetTickFailed,
}

impl From<rizer_erldist::NodeDownReason> for ClosedReason {
    fn from(r: rizer_erldist::NodeDownReason) -> Self {
        use rizer_erldist::NodeDownReason;
        match r {
            NodeDownReason::ConnectionClosed => ClosedReason::ConnectionClosed,
            NodeDownReason::NetTickTimeout => ClosedReason::NetTickTimeout,
            NodeDownReason::SendNetTickFailed => ClosedReason::SendNetTickFailed,
            // ConnectionSetupFailed is a dist-handshake failure; treat as
            // ConnectionClosed for the driver's close-reason mapping.
            NodeDownReason::ConnectionSetupFailed => ClosedReason::ConnectionClosed,
        }
    }
}

/// Errors from an [`AsyncClient`](crate::AsyncClient) or
/// [`drive_loop`](crate::drive_loop) that prevent an RPC from completing.
///
/// Generic over the adapter's error type `E` so typed adapter errors are
/// preserved (not stringified) for the caller to map into its own error type.
#[derive(Debug, thiserror::Error)]
pub enum DriveError<E: std::error::Error + 'static> {
    /// The per-call timeout elapsed before the reply arrived.
    #[error("rpc timed out after {0:?}")]
    Timeout(Duration),
    /// The peer node went down before the RPC completed.
    #[error("peer node went down: {0:?}")]
    NodeDown(ClosedReason),
    /// The underlying adapter returned an error.
    #[error("adapter error")]
    Adapter(#[source] E),
    /// The driver task ended unexpectedly (panic or explicit shutdown) while
    /// this call was in flight.
    #[error("driver task ended unexpectedly")]
    DriverGone,
}
