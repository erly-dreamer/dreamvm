//! Errors for the async file capability client.

use std::error::Error as StdError;

use erly_etf::Term;
use erly_file::FileError;
use erly_rpc_tokio::{ClosedReason, DriveError};

/// Errors returned by [`FileTokioClient`](crate::FileTokioClient).
#[derive(Debug, thiserror::Error)]
pub enum FileTokioClientError {
    /// Distribution connection or handshake failed.
    #[error("dist connect failed: {0}")]
    Connect(#[source] erly_erldist_tokio::DistTokioError),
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
    ZeroCreation(erly_rpc::ZeroCreation),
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
            DriveError::DriverGone { label } | DriveError::SpawnNotNegotiated { label } => {
                Self::DriverGone { call: label }
            }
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
