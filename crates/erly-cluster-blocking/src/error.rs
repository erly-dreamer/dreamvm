//! Error type for `erly-cluster-blocking`.
//!
//! [`ClusterClientError`] is the single error surface for all cluster-blocking
//! failure modes.
//!
//! # Variant mapping from `SessionError<A::Error>`
//!
//! `Session::drive` returns `SessionError<A::Error>`. Each variant maps to
//! `ClusterClientError` as follows:
//!
//! | `SessionError` variant     | `ClusterClientError` variant               |
//! |---------------------------|------------------------------------------|
//! | `Cluster(e)`              | `Cluster(SessionError::Cluster(e))`      |
//! | `Adapter(e)`              | `Adapter(Box::new(e))`                   |
//! | `Timeout`                 | `RpcTimeout { call }`                    |
//! | `BadReply { reason }`     | `Cluster(SessionError::BadReply { .. })` |
//! | `BadRpc(term)`            | `Cluster(SessionError::BadRpc(term))`    |
//! | `NodeDown`                | `NodeDown { call }`                      |
//!
//! `Adapter` errors from session verbs are boxed into the top-level `Adapter`
//! variant. This lets the generic `ClusterClient<A>` impl work with any adapter
//! (including `MockAdapter` in tests) while the `Cluster` variant retains a
//! clean `SessionError<DistBlockingError>` shape for production use.
//!
//! `RpcTimeout` and `NodeDown` carry a `call: &'static str` naming the verb
//! method. Because `Session::drive` does not carry an envelope label, the call
//! name is threaded from each `ClusterClient` method.

use erly_cluster::SessionError;
use erly_erldist::NodeDownReason;
use erly_erldist_blocking::DistBlockingError;
use erly_rpc::ZeroCreation;

/// Errors returned by [`crate::ClusterClient`] methods.
///
/// Covers the full failure space for a single-peer live client:
/// connection setup (`Connect`), adapter transport errors (`Adapter`),
/// all sans-io session errors (`Cluster`), and the live-only per-call
/// deadline (`RpcTimeout`) and channel-lost (`NodeDown`) variants.
#[derive(Debug, thiserror::Error)]
pub enum ClusterClientError {
    /// The EPMD lookup or dist handshake failed during
    /// [`ClusterClient::connect`].
    ///
    /// [`ClusterClient::connect`]: crate::ClusterClient::connect
    #[error("connect failed: {0}")]
    Connect(#[from] DistBlockingError),

    /// A session-level error (encode, decode, or bad-rpc).
    ///
    /// Wraps the adapter-agnostic part of `SessionError`. The
    /// `SessionError::Adapter`, `SessionError::Timeout`, and
    /// `SessionError::NodeDown` variants are promoted to dedicated top-level
    /// variants before this arm is reached.
    #[error("cluster session error: {0}")]
    Cluster(SessionError<DistBlockingError>),

    /// The transport adapter returned an error.
    ///
    /// Receives adapter errors from session verbs (erased from the generic
    /// `A::Error` to `Box<dyn Error>` so the generic `ClusterClient<A>` impl
    /// works with test adapters like `MockAdapter`).
    #[error("adapter error: {0}")]
    Adapter(Box<dyn std::error::Error + Send + Sync + 'static>),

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
    /// `LocalCaller` requires a non-zero creation (ADR 0012); a zero creation
    /// is the pre-distribution / local-encoding marker and is not valid for
    /// distribution-tier RPC. Surfaced by [`ClusterClient::connect`] rather
    /// than panicking on user-supplied input.
    ///
    /// [`HandshakeIdentity`]: erly_erldist::HandshakeIdentity
    /// [`ClusterClient::connect`]: crate::ClusterClient::connect
    #[error("handshake identity has creation=0; not valid for distribution-tier RPC")]
    ZeroCreation(#[from] ZeroCreation),

    /// The underlying connection was lost while waiting for a reply.
    ///
    /// `call` names the `ClusterClient` method that saw node-down.
    /// `reason` mirrors `SessionError::NodeDown`'s payload: the OTP-
    /// `nodedown_reason`-faithful coarse cause captured from the
    /// `DistEvent::Closed` event that purged the pending entry, or
    /// `None` if no `Closed` was observed in the same poll batch.
    #[error("node down during {call}")]
    NodeDown {
        /// Name of the ClusterClient method that saw the node-down event.
        call: &'static str,
        /// Captured dist-layer close reason, if any.
        reason: Option<NodeDownReason>,
    },
}

/// Map a `SessionError<E>` into a `ClusterClientError`, naming the verb.
///
/// Variant mapping:
/// - `Timeout`        -> `RpcTimeout { call }`
/// - `NodeDown`       -> `NodeDown { call }`
/// - `Adapter(e)`     -> `Adapter(Box::new(e))` (type-erased)
/// - `Cluster(e)`     -> `Cluster(SessionError::Cluster(e))`
/// - `BadReply { r }` -> `Cluster(SessionError::BadReply { reason: r })`
/// - `BadRpc(term)`   -> `Cluster(SessionError::BadRpc(term))`
///
/// The `Adapter` variant is type-erased so this function works generically
/// over any `A: Adapter` (including `MockAdapter` in tests). The remaining
/// variants carry no adapter-typed data and fold directly into
/// `Cluster(SessionError<DistBlockingError>)`.
///
/// Public so integration tests can verify the mapping invariants directly.
pub fn map_session_error<E>(err: SessionError<E>, call: &'static str) -> ClusterClientError
where
    E: std::error::Error + Send + Sync + 'static,
{
    match err {
        SessionError::Timeout => ClusterClientError::RpcTimeout { call },
        SessionError::NodeDown { reason } => ClusterClientError::NodeDown { call, reason },
        SessionError::Adapter(e) => ClusterClientError::Adapter(Box::new(e)),
        SessionError::Cluster(e) => ClusterClientError::Cluster(SessionError::Cluster(e)),
        SessionError::BadReply { reason } => {
            ClusterClientError::Cluster(SessionError::BadReply { reason })
        }
        SessionError::BadRpc(term) => ClusterClientError::Cluster(SessionError::BadRpc(term)),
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
