//! Error type for `rizer-cluster-live`.
//!
//! [`ClusterLiveError`] is the single error surface for all cluster-live
//! failure modes.
//!
//! # Variant mapping from `SessionError<A::Error>`
//!
//! `Session::drive` returns `SessionError<A::Error>`. Each variant maps to
//! `ClusterLiveError` as follows:
//!
//! | `SessionError` variant     | `ClusterLiveError` variant               |
//! |---------------------------|------------------------------------------|
//! | `Cluster(e)`              | `Cluster(SessionError::Cluster(e))`      |
//! | `Adapter(e)`              | `Adapter(Box::new(e))`                   |
//! | `Timeout`                 | `RpcTimeout { call }`                    |
//! | `BadReply { reason }`     | `Cluster(SessionError::BadReply { .. })` |
//! | `BadRpc(term)`            | `Cluster(SessionError::BadRpc(term))`    |
//! | `NodeDown`                | `NodeDown { call }`                      |
//!
//! `Adapter` errors from session verbs are boxed into the top-level `Adapter`
//! variant. This lets the generic `ClusterLive<A>` impl work with any adapter
//! (including `MockAdapter` in tests) while the `Cluster` variant retains a
//! clean `SessionError<DistBlockingError>` shape for production use.
//!
//! `RpcTimeout` and `NodeDown` carry a `call: &'static str` naming the verb
//! method. Because `Session::drive` does not carry an envelope label, the call
//! name is threaded from each `ClusterLive` method.

use rizer_cluster::SessionError;
use rizer_erldist::NodeDownReason;
use rizer_erldist_blocking::DistBlockingError;

/// Errors returned by [`crate::ClusterLive`] methods.
///
/// Covers the full failure space for a single-peer live client:
/// connection setup (`Connect`), adapter transport errors (`Adapter`),
/// all sans-io session errors (`Cluster`), and the live-only per-call
/// deadline (`RpcTimeout`) and channel-lost (`NodeDown`) variants.
#[derive(Debug, thiserror::Error)]
pub enum ClusterLiveError {
    /// The EPMD lookup or dist handshake failed during
    /// [`ClusterLive::connect`].
    ///
    /// [`ClusterLive::connect`]: crate::ClusterLive::connect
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
    /// `A::Error` to `Box<dyn Error>` so the generic `ClusterLive<A>` impl
    /// works with test adapters like `MockAdapter`).
    #[error("adapter error: {0}")]
    Adapter(Box<dyn std::error::Error + Send + Sync + 'static>),

    /// The per-call timeout elapsed before a reply arrived.
    ///
    /// `call` names the `ClusterLive` method that timed out (e.g.
    /// `"process_list"`, `"probe"`).
    #[error("RPC timeout in {call}")]
    RpcTimeout {
        /// Name of the ClusterLive method that timed out.
        call: &'static str,
    },

    /// The underlying connection was lost while waiting for a reply.
    ///
    /// `call` names the `ClusterLive` method that saw node-down.
    /// `reason` mirrors `SessionError::NodeDown`'s payload: the OTP-
    /// `nodedown_reason`-faithful coarse cause captured from the
    /// `DistEvent::Closed` event that purged the pending entry, or
    /// `None` if no `Closed` was observed in the same poll batch.
    #[error("node down during {call}")]
    NodeDown {
        /// Name of the ClusterLive method that saw the node-down event.
        call: &'static str,
        /// Captured dist-layer close reason, if any.
        reason: Option<NodeDownReason>,
    },
}

/// Map a `SessionError<E>` into a `ClusterLiveError`, naming the verb.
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
pub fn map_session_error<E>(err: SessionError<E>, call: &'static str) -> ClusterLiveError
where
    E: std::error::Error + Send + Sync + 'static,
{
    match err {
        SessionError::Timeout => ClusterLiveError::RpcTimeout { call },
        SessionError::NodeDown { reason } => ClusterLiveError::NodeDown { call, reason },
        SessionError::Adapter(e) => ClusterLiveError::Adapter(Box::new(e)),
        SessionError::Cluster(e) => ClusterLiveError::Cluster(SessionError::Cluster(e)),
        SessionError::BadReply { reason } => {
            ClusterLiveError::Cluster(SessionError::BadReply { reason })
        }
        SessionError::BadRpc(term) => ClusterLiveError::Cluster(SessionError::BadRpc(term)),
    }
}

// Compile-time guarantee that the error type is `Send + Sync + 'static`, so
// it threads cleanly through thread-pool / multi-node call sites. This
// transitively requires the inner `ClusterError` / `ReplyParseError` / `Term`
// (and the boxed adapter error) to be `Send + Sync` too. Type-checked only;
// never run.
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync + 'static>() {}
    assert_send_sync::<ClusterLiveError>();
};
