//! [`PoolLayout`] enum and per-layout actor hosting.

use std::num::NonZeroUsize;

/// Governs how the pool hosts peer actors.
///
/// The default ([`TaskPerPeer`](PoolLayout::TaskPerPeer)) gives the clearest
/// isolation: a panic in one peer's logic only kills that peer's task; the
/// rest of the pool is unaffected. Multiplexed mode reduces per-peer memory at
/// the cost of sharing a coordinator task among a group of peers.
#[derive(Debug, Clone, Default)]
pub enum PoolLayout {
    /// One tokio task per peer (default).
    ///
    /// Cleanest panic isolation. Scales to ~100K peers/process. Each peer's
    /// [`crate::actor::PeerActor`] runs independently in `tokio::spawn`.
    #[default]
    TaskPerPeer,

    /// One coordinator task drives `peers_per_task` peers via
    /// `FuturesUnordered`.
    ///
    /// Lower per-peer memory and task-header overhead at very high N (>100K).
    /// Trade-off: a panic in one peer's logic within the coordinator affects
    /// all peers sharing that coordinator. Consumers picking `Multiplexed`
    /// accept this trade-off explicitly.
    Multiplexed {
        /// How many peers share one coordinator task.
        peers_per_task: NonZeroUsize,
    },
}
