//! [`PoolLayout`] enum and per-layout actor hosting.

use std::num::NonZeroUsize;

/// Governs how the pool hosts peer actors.
///
/// The default ([`TaskPerPeer`](PoolLayout::TaskPerPeer)) is the right answer
/// for medium peer counts (low thousands). [`Multiplexed`](PoolLayout::Multiplexed)
/// reduces per-peer task-header overhead at very high peer counts (>>10K) by
/// sharing one coordinator task across a group of peers.
///
/// Both layouts catch per-peer panics and surface them as
/// [`PeerDownReason::Panicked`](rizer_dist_pool_types::PeerDownReason::Panicked)
/// events: a panic in one peer never affects other peers, regardless of
/// layout.
#[derive(Debug, Clone, Default)]
pub enum PoolLayout {
    /// One tokio task per peer (default).
    ///
    /// Each peer's [`crate::actor::PeerActor`] runs independently in
    /// `tokio::spawn`. Per-peer memory is ~2-10KB (task header + state).
    /// Scales to ~100K peers/process before task-header overhead dominates.
    #[default]
    TaskPerPeer,

    /// One coordinator task drives up to `peers_per_task` peers via
    /// `FuturesUnordered`.
    ///
    /// Lower per-peer memory at very high peer counts: the per-task header
    /// is amortised across the group, so per-peer overhead drops to roughly
    /// the future state size (<1KB typical). Coordinators are filled to
    /// capacity before a new one is created (fill-up placement); they stay
    /// alive until pool shutdown.
    Multiplexed {
        /// How many peers share one coordinator task. A coordinator is
        /// considered eligible for new placement while its live peer count
        /// is strictly less than this value.
        peers_per_task: NonZeroUsize,
    },
}
