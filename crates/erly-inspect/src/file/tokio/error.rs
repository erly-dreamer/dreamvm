//! Errors for the async file capability client.

use std::error::Error as StdError;

use crate::deps::erly_rpc::SpawnNotNegotiated;
use crate::deps::erly_rpc_tokio::{ClosedReason, DriveError};
use crate::file::FileError;
use erly_etf::Term;

/// Errors returned by [`FileTokioClient`](crate::file::tokio::FileTokioClient).
#[derive(Debug, thiserror::Error)]
pub enum FileTokioClientError {
    /// Distribution connection or handshake failed.
    #[error("dist connect failed: {0}")]
    Connect(#[source] crate::deps::erly_erldist_tokio::DistTokioError),
    /// The async adapter failed while driving a call.
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),
    /// The peer returned `{badrpc, Reason}`.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// RPC call label.
        call: &'static str,
        /// Reason preserved from the envelope.
        reason: Box<Term>,
    },
    /// The sans-io codec rejected the reply.
    #[error(transparent)]
    Codec(FileError),
    /// An erpc entry point was invoked against an `Rpc` built with
    /// `spawn_negotiated = false`. erpc requires `DFLAG_SPAWN` to have
    /// been negotiated at the dist handshake; construct the `Rpc` via
    /// `Rpc::new(local, true)` only when the adapter's
    /// `negotiated_flags()` contains `DFlag::Spawn`.
    #[error("spawn flag not negotiated: {0}")]
    SpawnNotNegotiated(#[source] SpawnNotNegotiated),
    /// The RPC deadline elapsed.
    #[error("rpc round-trip timed out for {call}")]
    RpcTimeout {
        /// RPC call label.
        call: &'static str,
    },
    /// The distribution channel closed before the reply arrived.
    #[error("dist channel went down before {call} completed ({reason:?})")]
    NodeDown {
        /// RPC call label.
        call: &'static str,
        /// Driver close reason.
        reason: ClosedReason,
    },
    /// The handshake identity used creation zero.
    #[error("handshake identity has zero creation: {0}")]
    ZeroCreation(crate::deps::erly_rpc::ZeroCreation),
    /// The background driver ended unexpectedly.
    #[error("async driver task ended unexpectedly during {call}")]
    DriverGone {
        /// RPC call label.
        call: &'static str,
    },
}

impl<E> From<DriveError<E>> for FileTokioClientError
where
    E: StdError + Send + Sync + 'static,
{
    fn from(error: DriveError<E>) -> Self {
        match error {
            DriveError::Timeout { label, .. } => Self::RpcTimeout { call: label },
            DriveError::NodeDown { label, reason } => Self::NodeDown {
                call: label,
                reason,
            },
            DriveError::Adapter(source) => Self::Adapter(Box::new(source)),
            DriveError::DriverGone { label } => Self::DriverGone { call: label },
            DriveError::SpawnNotNegotiated { .. } => Self::SpawnNotNegotiated(SpawnNotNegotiated),
        }
    }
}

impl From<FileError> for FileTokioClientError {
    fn from(error: FileError) -> Self {
        match error {
            FileError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            other => Self::Codec(other),
        }
    }
}

impl From<SpawnNotNegotiated> for FileTokioClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        FileTokioClientError::SpawnNotNegotiated(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_test_support::otp_harness::mock_async::MockAsyncError;

    #[test]
    fn from_drive_error_spawn_not_negotiated_maps_to_spawn_not_negotiated() {
        let err: FileTokioClientError =
            DriveError::<MockAsyncError>::SpawnNotNegotiated { label: "erpc_call" }.into();
        assert!(
            matches!(err, FileTokioClientError::SpawnNotNegotiated(_)),
            "expected SpawnNotNegotiated, got {err:?}"
        );
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = FileTokioClientError::from(SpawnNotNegotiated);
        assert!(matches!(err, FileTokioClientError::SpawnNotNegotiated(_)));
    }
}
