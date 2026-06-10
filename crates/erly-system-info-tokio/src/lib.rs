//! Async tokio client for `erlang:system_info/1`, `erlang:statistics/1`,
//! `erlang:memory/0,1`, `erlang:nodes/0,1,2`, and `erlang:system_flag/2`.
//!
//! The async counterpart of `erly-system-info-blocking`. Wraps the same
//! sans-io codec (`erly-system-info`) via `AsyncClient` from
//! `erly-rpc-tokio`.
//!
//! The primary entry point is [`SystemInfoTokioClient`]. See the crate's
//! scope doc at `docs/crates/erly-system-info-tokio.md`.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `erly-erldist-tokio` (also layer 5) per ADR 0009.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod client;
pub mod error;

pub use client::SystemInfoTokioClient;
pub use error::SystemInfoTokioClientError;

// Re-export the sans-io sibling's typed shapes per ADR 0017's API-stability
// commitment: the surface matches the pre-split `erly-system-info`.
pub use erly_system_info::{
    BuildKind, EmuFlavor, ErrorKey, MemorySnapshot, MemoryType, MicrostateAccountingAction,
    MultiSchedulingBlockState, MultiSchedulingState, NodeFilter, NodeInfo, NodeTypeInfo,
    NodesInfoOptions, RpcEnvelope, SchedulerWallTime, StatisticsKey, StatisticsValue, SystemFlag,
    SystemFlagPrevious, SystemInfo, SystemInfoError, SystemInfoKey, SystemInfoValue,
    TermDescription, TimeOffset, TimeWarpMode,
};

// Re-export upstream dist / connection types consumers compose with.
pub use erly_erldist::{AsyncAdapter, DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_tokio::ConnectOptions;

// Re-export `ShutdownResult` and `ClosedReason` so consumers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use erly_rpc_tokio::{ClosedReason, ShutdownResult};
