//! Connection pool for `erly-erldist` adapters, keyed by `NodeName`.
//!
//! Thread-per-peer per ADR 0030. Workers self-drive: each blocks in
//! `adapter.poll(LONG_TIMEOUT)` and wakes on I/O or `waker.wake()`. No
//! `tick` method; consumers call `with_peer` for per-peer operations and
//! `fan_out` for parallel fleet-wide operations.
//!
//! See `docs/crates/erly-dist-pool-blocking.md` for scope, reconnect math,
//! design rationale, and composability notes with `erly-anchor`.
//!
//! Layer 6 per `crates/xtask/src/main.rs::layer_map`. Generic over
//! `erly_erldist::Adapter + Send + 'static`; blocking thread-per-peer; no
//! async runtime.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod pool;

pub mod error;
pub mod types;

pub use erly_erldist::Adapter;
pub use erly_rpc::LocalCaller;
pub use error::{ConnectError, PoolError};
pub use pool::Pool;
pub use types::{
    FanOutError, FanOutResult, PeerDownReason, PeerSnapshot, PeerState, PoolConfig, PoolEvent,
    ReconnectPolicy, ShutdownResult, SkipReason,
};
