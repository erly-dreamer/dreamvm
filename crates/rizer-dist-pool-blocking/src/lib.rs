//! Connection pool for `rizer-erldist` adapters, keyed by `NodeName`.
//!
//! Owns the per-peer connection lifecycle, reconnect policy, lifecycle event
//! emission, and a fan-out primitive that runs a per-node operation across
//! every currently-healthy peer with per-target failure isolation.
//!
//! Shape: blocking and tick-driven. No threads are spawned; the consumer
//! drives state via [`Pool::tick`] from their event loop.
//!
//! See `docs/crates/rizer-dist-pool-blocking.md` for scope, reconnect math, design
//! rationale, and composability notes with `rizer-anchor`.
//!
//! Layer 6 per `crates/xtask/src/main.rs::layer_map`. Generic over
//! `rizer_erldist::Adapter`; sans-async-runtime.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod pool;

pub mod error;
pub mod types;

pub use error::{ConnectError, PoolError};
pub use pool::Pool;
pub use rizer_erldist::Adapter;
pub use types::{
    FanOutError, FanOutResult, PeerDownReason, PeerSnapshot, PeerState, PoolConfig, PoolEvent,
    ReconnectPolicy, ShutdownResult, SkipReason,
};
