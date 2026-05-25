//! Re-exports of shared pool types from `rizer-dist-pool-types`.
//!
//! All type declarations live in `rizer-dist-pool-types` so that
//! `rizer-dist-pool-blocking` and `rizer-dist-pool-tokio` are siblings
//! rather than one being upstream of the other.

pub use rizer_dist_pool_types::{
    FanOutError, FanOutResult, PeerDownReason, PeerSnapshot, PeerState, PoolConfig, PoolEvent,
    ReconnectPolicy, ShutdownResult, SkipReason,
};
