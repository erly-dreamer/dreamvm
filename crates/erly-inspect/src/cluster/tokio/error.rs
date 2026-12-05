//! Error type for `erly_inspect::cluster::tokio`.
//!
//! [`ClusterTokioClientError`] is the error surface returned by every
//! [`crate::cluster::tokio::ClusterTokioClient`] method. Session-level failures (encode,
//! decode, bad-rpc, unexpected reply) are wrapped in the [`Cluster`]
//! variant carrying a [`SessionError`]; the time-critical control-flow
//! outcomes (timeout, node-down, adapter error) get dedicated variants so
//! callers can match them without downcasting.
//!
//! [`Cluster`]: ClusterTokioClientError::Cluster

use crate::cluster::SessionError;
use crate::deps::erly_erldist::NodeDownReason;
use crate::deps::erly_erldist_tokio::DistTokioError;

/// Errors returned by [`crate::cluster::tokio::ClusterTokioClient`] methods.
#[derive(Debug, thiserror::Error)]
pub enum ClusterTokioClientError {
    /// The EPMD lookup or dist handshake failed during
    /// [`ClusterTokioClient::connect`].
    ///
    /// [`ClusterTokioClient::connect`]: crate::cluster::tokio::ClusterTokioClient::connect
    #[error("connect failed: {0}")]
    Connect(#[from] DistTokioError),

    /// A session-level error (encode, decode, or bad-rpc) from `call`.
    ///
    /// Wraps the adapter-agnostic part of `SessionError`. The
    /// `SessionError::Adapter`, `SessionError::Timeout`, and
    /// `SessionError::NodeDown` variants are promoted to dedicated top-level
    /// variants before this arm is reached.
    #[error("cluster session error during {call}: {source}")]
    Cluster {
        /// Name of the `ClusterTokioClient` method that encountered the error.
        call: &'static str,
        /// Typed session error.
        source: SessionError<DistTokioError>,
    },

    /// The transport adapter returned an error while executing `call`.
    ///
    /// Adapter errors from drive-loop verbs are type-erased into
    /// `Box<dyn Error>` so the generic `ClusterTokioClient<A>` works with any
    /// adapter (including `MockAsyncAdapter` in tests) while the `Cluster`
    /// variant retains a clean `SessionError<DistTokioError>` shape for
    /// production use.
    #[error("adapter error during {call}: {source}")]
    Adapter {
        /// Name of the `ClusterTokioClient` method that encountered the error.
        call: &'static str,
        /// Typed adapter error.
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },

    /// The per-call timeout elapsed before a reply arrived.
    ///
    /// `call` names the `ClusterTokioClient` method that timed out.
    #[error("RPC timeout in {call}")]
    RpcTimeout {
        /// Name of the method that timed out.
        call: &'static str,
    },

    /// The underlying connection was lost while waiting for a reply.
    ///
    /// `call` names the `ClusterTokioClient` method that saw node-down.
    /// `reason` carries the dist-layer close reason captured from the
    /// `DistEvent::Closed` event that purged the pending entry, or `None`
    /// if no `Closed` was observed in the same poll batch. A captured
    /// reason is included in the default display.
    #[error(
        "node down during {call}{}",
        reason.as_ref().map(|r| format!(" ({r:?})")).unwrap_or_default()
    )]
    NodeDown {
        /// Name of the method that saw the node-down event.
        call: &'static str,
        /// Captured dist-layer close reason, if any.
        reason: Option<NodeDownReason>,
    },

    /// The caller-supplied [`HandshakeIdentity`] carried `creation == 0`,
    /// which is not a valid distribution-tier caller identity.
    ///
    /// [`HandshakeIdentity`]: erly_dist::HandshakeIdentity
    #[error("handshake identity has zero creation: {0}")]
    ZeroCreation(crate::deps::erly_rpc::ZeroCreation),
}

/// Map a `SessionError<E>` into a `ClusterTokioClientError`, naming the verb.
///
/// Variant mapping:
/// - `Timeout`        -> `RpcTimeout { call }`
/// - `NodeDown`       -> `NodeDown { call, reason }`
/// - `Adapter(e)`     -> `Adapter { call, source: Box::new(e) }`
/// - `Cluster(e)`     -> `Cluster { call, source: SessionError::Cluster(e) }`
/// - `BadReply { r }` -> `Cluster { call, source: SessionError::BadReply { reason: r } }`
/// - `BadRpc(term)`   -> `Cluster { call, source: SessionError::BadRpc(term) }`
pub fn map_session_error<E>(err: SessionError<E>, call: &'static str) -> ClusterTokioClientError
where
    E: std::error::Error + Send + Sync + 'static,
{
    match err {
        SessionError::Timeout => ClusterTokioClientError::RpcTimeout { call },
        SessionError::NodeDown { reason } => ClusterTokioClientError::NodeDown { call, reason },
        SessionError::Adapter(e) => ClusterTokioClientError::Adapter {
            call,
            source: Box::new(e),
        },
        SessionError::Cluster(e) => ClusterTokioClientError::Cluster {
            call,
            source: SessionError::Cluster(e),
        },
        SessionError::BadReply { reason } => ClusterTokioClientError::Cluster {
            call,
            source: SessionError::BadReply { reason },
        },
        SessionError::BadRpc(term) => ClusterTokioClientError::Cluster {
            call,
            source: SessionError::BadRpc(term),
        },
    }
}

// Compile-time guarantee that the error type is `Send + Sync + 'static`.
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync + 'static>() {}
    assert_send_sync::<ClusterTokioClientError>();
};
