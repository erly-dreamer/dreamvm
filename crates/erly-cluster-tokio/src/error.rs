//! Error type for `erly-cluster-tokio`.
//!
//! [`ClusterTokioClientError`] mirrors `erly-cluster-blocking::ClusterClientError`,
//! replacing `DistBlockingError` with `DistTokioError` and adding `DriverGone`
//! for the async-tier case where the internal drive loop exits unexpectedly.
//!
//! # Variant mapping from `SessionError<A::Error>`
//!
//! The async drive loop in `client.rs` maps `SessionError` variants identically
//! to the blocking sibling's `map_session_error`, with the adapter error
//! type-erased for generic `A`.
//!
//! | `SessionError` variant     | `ClusterTokioClientError` variant           |
//! |---------------------------|-------------------------------------------|
//! | `Cluster(e)`              | `Cluster(SessionError::Cluster(e))`       |
//! | `Adapter(e)`              | `Adapter(Box::new(e))`                    |
//! | `Timeout`                 | `RpcTimeout { call }`                     |
//! | `BadReply { reason }`     | `Cluster(SessionError::BadReply { .. })`  |
//! | `BadRpc(term)`            | `Cluster(SessionError::BadRpc(term))`     |
//! | `NodeDown { reason }`     | `NodeDown { call, reason }`               |

use erly_cluster::SessionError;
use erly_erldist::NodeDownReason;
use erly_erldist_tokio::DistTokioError;

/// Errors returned by [`crate::ClusterTokioClient`] methods.
#[derive(Debug, thiserror::Error)]
pub enum ClusterTokioClientError {
    /// The EPMD lookup or dist handshake failed during
    /// [`ClusterTokioClient::connect`].
    ///
    /// [`ClusterTokioClient::connect`]: crate::ClusterTokioClient::connect
    #[error("connect failed: {0}")]
    Connect(#[from] DistTokioError),

    /// A session-level error (encode, decode, or bad-rpc).
    ///
    /// Wraps the adapter-agnostic part of `SessionError`. The
    /// `SessionError::Adapter`, `SessionError::Timeout`, and
    /// `SessionError::NodeDown` variants are promoted to dedicated top-level
    /// variants before this arm is reached.
    #[error("cluster session error: {0}")]
    Cluster(SessionError<DistTokioError>),

    /// The transport adapter returned an error.
    ///
    /// Adapter errors from drive-loop verbs are type-erased into
    /// `Box<dyn Error>` so the generic `ClusterTokioClient<A>` works with any
    /// adapter (including `MockAsyncAdapter` in tests) while the `Cluster`
    /// variant retains a clean `SessionError<DistTokioError>` shape for
    /// production use.
    #[error("adapter error: {0}")]
    Adapter(Box<dyn std::error::Error + Send + Sync + 'static>),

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
    /// `reason` mirrors `SessionError::NodeDown`'s payload: the OTP-
    /// `nodedown_reason`-faithful coarse cause captured from the
    /// `DistEvent::Closed` event that purged the pending entry, or `None`
    /// if no `Closed` was observed in the same poll batch.
    #[error("node down during {call}")]
    NodeDown {
        /// Name of the method that saw the node-down event.
        call: &'static str,
        /// Captured dist-layer close reason, if any.
        reason: Option<NodeDownReason>,
    },

    /// The caller-supplied [`HandshakeIdentity`] carried `creation == 0`,
    /// which is not a valid distribution-tier caller identity (ADR 0012).
    ///
    /// [`HandshakeIdentity`]: erly_erldist::HandshakeIdentity
    #[error("handshake identity has zero creation: {0}")]
    ZeroCreation(erly_rpc::ZeroCreation),
}

/// Map a `SessionError<E>` into a `ClusterTokioClientError`, naming the verb.
///
/// Variant mapping:
/// - `Timeout`        -> `RpcTimeout { call }`
/// - `NodeDown`       -> `NodeDown { call }`
/// - `Adapter(e)`     -> `Adapter(Box::new(e))` (type-erased)
/// - `Cluster(e)`     -> `Cluster(SessionError::Cluster(e))`
/// - `BadReply { r }` -> `Cluster(SessionError::BadReply { reason: r })`
/// - `BadRpc(term)`   -> `Cluster(SessionError::BadRpc(term))`
///
/// Public so integration tests can verify the mapping invariants directly.
pub fn map_session_error<E>(err: SessionError<E>, call: &'static str) -> ClusterTokioClientError
where
    E: std::error::Error + Send + Sync + 'static,
{
    match err {
        SessionError::Timeout => ClusterTokioClientError::RpcTimeout { call },
        SessionError::NodeDown { reason } => ClusterTokioClientError::NodeDown { call, reason },
        SessionError::Adapter(e) => ClusterTokioClientError::Adapter(Box::new(e)),
        SessionError::Cluster(e) => ClusterTokioClientError::Cluster(SessionError::Cluster(e)),
        SessionError::BadReply { reason } => {
            ClusterTokioClientError::Cluster(SessionError::BadReply { reason })
        }
        SessionError::BadRpc(term) => ClusterTokioClientError::Cluster(SessionError::BadRpc(term)),
    }
}

// Compile-time guarantee that the error type is `Send + Sync + 'static`.
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync + 'static>() {}
    assert_send_sync::<ClusterTokioClientError>();
};
