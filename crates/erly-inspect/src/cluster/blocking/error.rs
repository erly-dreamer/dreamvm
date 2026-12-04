//! Error type for `erly_inspect::cluster::blocking`.
//!
//! [`ClusterClientError`] is the single error surface for all
//! [`ClusterClient`](crate::cluster::blocking::ClusterClient) methods. It covers connection setup
//! ([`Connect`](ClusterClientError::Connect)), adapter transport errors
//! ([`Adapter`](ClusterClientError::Adapter)), session-level encode, decode,
//! and bad-rpc failures ([`Cluster`](ClusterClientError::Cluster)), the
//! per-call deadline ([`RpcTimeout`](ClusterClientError::RpcTimeout)),
//! connection loss ([`NodeDown`](ClusterClientError::NodeDown)), and the
//! zero-creation identity rejection
//! ([`ZeroCreation`](ClusterClientError::ZeroCreation)).

use crate::cluster::SessionError;
use crate::deps::erly_erldist::NodeDownReason;
use crate::deps::erly_erldist_blocking::DistBlockingError;
use crate::deps::erly_rpc::ZeroCreation;

/// Errors returned by [`crate::cluster::blocking::ClusterClient`] methods.
///
/// Covers the full failure space for a single-peer live client:
/// connection setup (`Connect`), the zero-creation identity rejection
/// (`ZeroCreation`), adapter transport errors (`Adapter`), the live-only
/// per-call deadline (`RpcTimeout`) and channel-lost (`NodeDown`)
/// variants, and `Cluster` for the remaining session errors (encode,
/// decode, and bad-rpc) that have no dedicated variant.
#[derive(Debug, thiserror::Error)]
pub enum ClusterClientError {
    /// The EPMD lookup or dist handshake failed during
    /// [`ClusterClient::connect`].
    ///
    /// [`ClusterClient::connect`]: crate::cluster::blocking::ClusterClient::connect
    #[error("connect failed: {0}")]
    Connect(#[from] DistBlockingError),

    /// A session-level error (encode, decode, or bad-rpc) from `call`.
    ///
    /// Wraps the adapter-agnostic part of `SessionError`. The
    /// `SessionError::Adapter`, `SessionError::Timeout`, and
    /// `SessionError::NodeDown` variants are promoted to dedicated top-level
    /// variants before this arm is reached.
    #[error("cluster session error during {call}: {source}")]
    Cluster {
        /// Name of the `ClusterClient` method that encountered the error.
        call: &'static str,
        /// Typed session error.
        source: SessionError<DistBlockingError>,
    },

    /// The transport adapter returned an error while executing `call`.
    ///
    /// Adapter errors from session verbs are type-erased to
    /// `Box<dyn Error>` so the generic `ClusterClient<A>` works with any
    /// adapter implementation.
    #[error("adapter error during {call}: {source}")]
    Adapter {
        /// Name of the `ClusterClient` method that encountered the error.
        call: &'static str,
        /// Typed adapter error.
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },

    /// The per-call timeout elapsed before a reply arrived.
    ///
    /// `call` names the `ClusterClient` method that timed out (e.g.
    /// `"process_list"`, `"probe"`).
    #[error("RPC timeout in {call}")]
    RpcTimeout {
        /// Name of the ClusterClient method that timed out.
        call: &'static str,
    },

    /// The caller-supplied [`HandshakeIdentity`] had `creation == 0`.
    ///
    /// A zero creation is the pre-distribution, local-encoding marker and is
    /// not valid for distribution-tier RPC. Surfaced by
    /// [`ClusterClient::connect`] rather than panicking on user-supplied input.
    ///
    /// [`HandshakeIdentity`]: erly_dist::HandshakeIdentity
    /// [`ClusterClient::connect`]: crate::cluster::blocking::ClusterClient::connect
    #[error("handshake identity has creation=0; not valid for distribution-tier RPC")]
    ZeroCreation(#[from] ZeroCreation),

    /// The underlying connection was lost while waiting for a reply.
    ///
    /// `call` names the `ClusterClient` method that saw the node-down event.
    /// `reason` carries the dist-layer close reason captured from the
    /// `DistEvent::Closed` event that purged the pending entry, or `None` if
    /// no `Closed` was observed in the same poll batch. A captured reason
    /// is included in the default display.
    #[error(
        "node down during {call}{}",
        reason.as_ref().map(|r| format!(" ({r:?})")).unwrap_or_default()
    )]
    NodeDown {
        /// Name of the ClusterClient method that saw the node-down event.
        call: &'static str,
        /// Captured dist-layer close reason, if any.
        reason: Option<NodeDownReason>,
    },
}

/// Map a `SessionError<E>` into a [`ClusterClientError`], naming the verb.
///
/// Variant mapping:
/// - `Timeout`        -> [`RpcTimeout`](ClusterClientError::RpcTimeout) `{ call }`
/// - `NodeDown`       -> [`NodeDown`](ClusterClientError::NodeDown) `{ call, reason }`
/// - `Adapter(e)`     -> [`Adapter`](ClusterClientError::Adapter) `{ call, source }`
/// - `Cluster(e)`     -> [`Cluster`](ClusterClientError::Cluster) `{ call, source: SessionError::Cluster(e) }`
/// - `BadReply { r }` -> [`Cluster`](ClusterClientError::Cluster) `{ call, source: SessionError::BadReply { reason: r } }`
/// - `BadRpc(term)`   -> [`Cluster`](ClusterClientError::Cluster) `{ call, source: SessionError::BadRpc(term) }`
///
/// The `Adapter` variant is type-erased so this function works over any
/// `A: Adapter`. The remaining variants carry no adapter-typed data and fold
/// into `Cluster { call, source: SessionError<DistBlockingError> }`.
pub fn map_session_error<E>(err: SessionError<E>, call: &'static str) -> ClusterClientError
where
    E: std::error::Error + Send + Sync + 'static,
{
    match err {
        SessionError::Timeout => ClusterClientError::RpcTimeout { call },
        SessionError::NodeDown { reason } => ClusterClientError::NodeDown { call, reason },
        SessionError::Adapter(e) => ClusterClientError::Adapter {
            call,
            source: Box::new(e),
        },
        SessionError::Cluster(e) => ClusterClientError::Cluster {
            call,
            source: SessionError::Cluster(e),
        },
        SessionError::BadReply { reason } => ClusterClientError::Cluster {
            call,
            source: SessionError::BadReply { reason },
        },
        SessionError::BadRpc(term) => ClusterClientError::Cluster {
            call,
            source: SessionError::BadRpc(term),
        },
    }
}

// Compile-time guarantee that the error type is `Send + Sync + 'static`, so
// it threads cleanly through thread-pool / multi-node call sites. This
// transitively requires the inner `ClusterError` / `ReplyParseError` / `Term`
// (and the boxed adapter error) to be `Send + Sync` too. Type-checked only;
// never run.
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync + 'static>() {}
    assert_send_sync::<ClusterClientError>();
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_down_display_includes_captured_reason() {
        let err = ClusterClientError::NodeDown {
            call: "process_list",
            reason: Some(NodeDownReason::NetTickTimeout),
        };
        let msg = err.to_string();
        assert!(msg.contains("node down during process_list"), "{msg}");
        assert!(
            msg.contains("NetTickTimeout"),
            "display must include the captured close reason, got {msg}"
        );

        let without_reason = ClusterClientError::NodeDown {
            call: "process_list",
            reason: None,
        };
        assert_eq!(
            without_reason.to_string(),
            "node down during process_list",
            "a missing close reason must render as before"
        );
    }
}
