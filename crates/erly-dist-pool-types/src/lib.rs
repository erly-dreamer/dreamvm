//! Shared sans-io types for the erly dist-pool tier.
//!
//! Both `erly-dist-pool-blocking` and `erly-dist-pool-tokio` depend on this
//! crate so that the two pool crates are siblings rather than one being
//! upstream of the other for shared type definitions.
//!
//! See `docs/crates/erly-dist-pool-types.md` for scope and design rationale.
//!
//! Layer 4 per `crates/xtask/src/main.rs::layer_map`. Sans-io; no runtime dep.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod error;
pub mod types;

pub use error::{ConnectError, PoolError};
pub use types::{
    FanOutError, FanOutResult, PeerDownReason, PeerSnapshot, PeerState, PoolConfig, PoolEvent,
    ReconnectPolicy, ShutdownResult, SkipReason,
};
