//! Re-exports of shared pool types from `erly-dist-pool-types`.
//!
//! All type declarations live in `erly-dist-pool-types` so that
//! `erly-dist-pool-blocking` and `erly-dist-pool-tokio` are siblings
//! rather than one being upstream of the other.

pub use erly_dist_pool_types::{
    FanOutError, FanOutResult, PeerDownReason, PeerFailure, PeerSnapshot, PeerState, PoolConfig,
    PoolEvent, ReconnectPolicy, ShutdownResult, SkipReason,
};
