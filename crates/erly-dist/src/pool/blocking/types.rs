//! Re-exports of shared pool types from [`crate::pool`].
//!
//! All type declarations live in [`crate::pool`] so that the blocking
//! and tokio pool modules are siblings rather than one being upstream
//! of the other.

pub use crate::pool::{
    FanOutError, FanOutResult, PeerDownReason, PeerFailure, PeerSnapshot, PeerState, PoolConfig,
    PoolEvent, ReconnectPolicy, ShutdownResult, SkipReason,
};
