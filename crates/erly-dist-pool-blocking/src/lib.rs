//! Connection pool for `erly-erldist` adapters, keyed by `NodeName`.
//!
//! Owns the per-peer connection lifecycle, reconnect policy, lifecycle event
//! emission, and a fan-out primitive that runs a per-node operation across
//! every currently-healthy peer with per-target failure isolation.
//!
//! Shape: blocking and tick-driven. No threads are spawned; the consumer
//! drives state via [`Pool::tick`] from their event loop.
//!
//! See `docs/crates/erly-dist-pool-blocking.md` for scope, reconnect math, design
//! rationale, and composability notes with `erly-anchor`.
//!
//! Layer 6 per `crates/xtask/src/main.rs::layer_map`. Generic over
//! `erly_erldist::Adapter`; sans-async-runtime.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod pool;

pub mod error;
pub mod types;

pub use erly_erldist::Adapter;
pub use error::{ConnectError, PoolError};
pub use pool::Pool;
pub use types::{
    FanOutError, FanOutResult, PeerDownReason, PeerSnapshot, PeerState, PoolConfig, PoolEvent,
    ReconnectPolicy, ShutdownResult, SkipReason,
};
