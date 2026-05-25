//! Tokio-specific error types for `rizer-dist-pool-tokio`.
//!
//! The shared [`PoolError`] and [`ConnectError`] types live in
//! `rizer-dist-pool-types`; this module adds errors that arise only in the
//! tokio pool tier (task channel failures, send-on-shutdown, etc.).

pub use rizer_dist_pool_types::{ConnectError, PoolError};

/// Tokio-pool-specific errors that cannot occur in the sans-io or blocking
/// pools.
///
/// These are returned by methods whose failure modes are specific to the
/// async task-per-peer architecture (task panics, shutdown races, etc.).
#[derive(Debug, thiserror::Error)]
pub enum PoolTokioError {
    /// The named peer's worker task has panicked and is no longer reachable.
    ///
    /// The pool detects this when the per-peer command channel becomes
    /// permanently closed. A new peer task will be spawned on the next
    /// reconnect attempt per the peer's [`rizer_dist_pool_types::ReconnectPolicy`].
    #[error("peer task panicked: {node}")]
    TaskPanicked {
        /// The peer whose task panicked.
        node: rizer_symbols::NodeName,
    },
}
