//! Multiplexed coordinator: one tokio task drives a group of peer actors via
//! `FuturesUnordered`.
//!
//! Used by [`PoolLayout::Multiplexed`](crate::pool::tokio::PoolLayout::Multiplexed).
//! `TaskPerPeer` does not touch this module.
//!
//! ## Lifecycle
//!
//! - Spawned lazily by [`crate::pool::tokio::pool::Pool`] when no existing coordinator has
//!   capacity for a new peer.
//! - Runs until the pool drops its `new_peer_tx` (i.e. on `shutdown()`),
//!   then drains any remaining peer futures and exits.
//! - Per-peer panics are captured at the peer-future boundary
//!   (see [`crate::pool::tokio::pool::build_peer_body`]); a panicking peer surfaces a
//!   [`PoolEvent::PeerDown`](crate::pool::PoolEvent::PeerDown)
//!   with reason `Panicked` and does NOT affect other peers sharing the
//!   coordinator.
//!
//! ## Bookkeeping
//!
//! The `live_count` atomic is shared with the pool: the pool increments
//! before sending a new peer future; the coordinator decrements when a peer
//! future completes (regardless of whether it returned normally, exited on
//! adapter close, or unwound via panic-capture). The pool reads this count
//! during placement to decide whether the coordinator still has capacity.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ::tokio::sync::mpsc;
use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;

/// Identity for a coordinator instance within one pool.
///
/// Monotonically increasing; never reused. Used to look up coordinator
/// handles and to tag `PeerHost::Coordinator` entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct CoordinatorId(pub(crate) u64);

/// Drive a multiplexed group of peer actor futures.
///
/// Returns when `new_peer_rx` is closed (pool shutdown) and the
/// `FuturesUnordered` has drained.
pub(crate) async fn run_coordinator(
    mut new_peer_rx: mpsc::UnboundedReceiver<BoxFuture<'static, ()>>,
    live_count: Arc<AtomicUsize>,
) {
    let mut peers: FuturesUnordered<BoxFuture<'static, ()>> = FuturesUnordered::new();

    loop {
        if peers.is_empty() {
            // Nothing to poll; block waiting for either a new peer or
            // shutdown (sender dropped).
            match new_peer_rx.recv().await {
                Some(fut) => peers.push(fut),
                None => return,
            }
        } else {
            ::tokio::select! {
                biased;

                maybe_fut = new_peer_rx.recv() => {
                    match maybe_fut {
                        Some(fut) => peers.push(fut),
                        None => {
                            // Pool dropped the sender; drain remaining peer
                            // futures so their cleanup (PeerDown emission)
                            // runs before we exit, then return.
                            while peers.next().await.is_some() {
                                live_count.fetch_sub(1, Ordering::Relaxed);
                            }
                            return;
                        }
                    }
                }

                completion = peers.next() => {
                    // Reached only when `peers` is non-empty (the outer
                    // `if peers.is_empty()` guard above); `next()` on a
                    // non-empty `FuturesUnordered` resolves to `Some(_)`.
                    let Some(()) = completion else {
                        unreachable!(
                            "FuturesUnordered::next returned None on a non-empty stream"
                        );
                    };
                    // A peer's future completed (normal exit, adapter close,
                    // or caught panic). Decrement so the pool can reuse the
                    // slot.
                    live_count.fetch_sub(1, Ordering::Relaxed);
                }
            }
        }
    }
}
