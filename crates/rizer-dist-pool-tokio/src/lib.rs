//! Tokio async connection pool for `rizer-erldist` async adapters, keyed by
//! [`NodeName`](rizer_symbols::NodeName).
//!
//! Owns N peer connections and their lifecycle (connect, reconnect, shutdown).
//! Default layout: one tokio task per peer (`TaskPerPeer`). Alternate layout:
//! one coordinator task drives N peers via `FuturesUnordered` (`Multiplexed`).
//! Both layouts expose the same public API.
//!
//! Entry points:
//! - [`Pool::with_connector`] -- build a pool.
//! - [`Pool::add_peer`] / [`Pool::remove_peer`] -- manage peers.
//! - [`Pool::with_peer`] -- run a closure on a named peer's task.
//! - [`Pool::fan_out`] -- parallel operation across all healthy peers.
//! - [`Pool::shutdown`] -- graceful drain.
//!
//! See `docs/crates/rizer-dist-pool-tokio.md` for scope, performance budget,
//! layout trade-offs, and design rationale.
//!
//! Layer 6 per `crates/xtask/src/main.rs::layer_map`. Async per ADR 0002
//! (tokio; no blocking I/O at this tier).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod actor;
mod coordinator;
mod layout;
mod pool;

pub mod error;

pub use error::PoolTokioError;
pub use layout::PoolLayout;
pub use pool::{EventStream, Pool};

// Re-export shared pool types so callers need only this crate.
pub use rizer_dist_pool_types::{
    ConnectError, FanOutError, FanOutResult, PeerDownReason, PeerSnapshot, PeerState, PoolConfig,
    PoolError, PoolEvent, ReconnectPolicy, ShutdownResult, SkipReason,
};

// Re-export the async adapter trait and LocalCaller for convenience.
pub use rizer_erldist::AsyncAdapter;
pub use rizer_rpc::LocalCaller;
