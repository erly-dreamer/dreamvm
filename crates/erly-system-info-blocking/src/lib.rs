//! Blocking client for `erlang:system_info/1`, `erlang:statistics/1`,
//! `erlang:memory/0,1`, `erlang:nodes/0,1,2`, and
//! `erlang:system_flag/2`.
//!
//! Pairs with the sans-io codec in `erly-system-info` per ADR 0017:
//! the codec owns the wire shapes and decoders; this crate owns the
//! connection-driving client.
//!
//! See `docs/crates/erly-system-info-blocking.md` for full scope.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `erly-erldist-blocking` (also layer 5) per ADR 0009.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::{NodesWithInfoIter, SystemInfoClient};
pub use erly_erldist_blocking::Adapter;
pub use error::SystemInfoClientError;

// Re-export the sans-io sibling's typed shapes per ADR 0017's API-
// stability commitment: the surface matches the pre-split
// `erly-system-info`.
pub use erly_system_info::{
    BuildKind, EmuFlavor, ErrorKey, MemorySnapshot, MemoryType, MicrostateAccountingAction,
    MultiSchedulingBlockState, MultiSchedulingState, NodeFilter, NodeInfo, NodeTypeInfo,
    NodesInfoOptions, RpcEnvelope, SchedulerWallTime, StatisticsKey, StatisticsValue, SystemFlag,
    SystemFlagPrevious, SystemInfo, SystemInfoError, SystemInfoKey, SystemInfoValue,
    TermDescription, TimeOffset, TimeWarpMode,
};

// Re-export upstream dist / connection types consumers compose with.
pub use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_blocking::ConnectOptions;
