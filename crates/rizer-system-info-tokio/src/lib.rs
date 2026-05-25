//! Async tokio client for `erlang:system_info/1`, `erlang:statistics/1`,
//! `erlang:memory/0,1`, `erlang:nodes/0,1,2`, and `erlang:system_flag/2`.
//!
//! The async counterpart of `rizer-system-info-blocking`. Wraps the same
//! sans-io codec (`rizer-system-info`) via `AsyncClient` from
//! `rizer-rpc-tokio`.
//!
//! The primary entry point is [`SystemInfoTokioClient`]. See the crate's
//! scope doc at `docs/crates/rizer-system-info-tokio.md`.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-tokio` (also layer 5) per ADR 0009.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod client;
pub mod error;

pub use client::SystemInfoTokioClient;
pub use error::SystemInfoTokioClientError;

// Re-export the sans-io sibling's typed shapes per ADR 0017's API-stability
// commitment: the surface matches the pre-split `rizer-system-info`.
pub use rizer_system_info::{
    BuildKind, EmuFlavor, ErrorKey, MemorySnapshot, MemoryType, MicrostateAccountingAction,
    MultiSchedulingBlockState, MultiSchedulingState, NodeFilter, NodeInfo, NodeTypeInfo,
    NodesInfoOptions, RpcEnvelope, SchedulerWallTime, StatisticsKey, StatisticsValue, SystemFlag,
    SystemFlagPrevious, SystemInfo, SystemInfoError, SystemInfoKey, SystemInfoValue,
    TermDescription, TimeOffset, TimeWarpMode,
};

// Re-export upstream dist / connection types consumers compose with.
pub use rizer_erldist::{AsyncAdapter, DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_tokio::ConnectOptions;
