//! Blocking client for `erlang:system_info/1`, `erlang:statistics/1`,
//! `erlang:memory/0,1`, `erlang:nodes/0,1,2`, and
//! `erlang:system_flag/2`.
//!
//! Pairs with the sans-io codec in `rizer-system-info` per ADR 0017:
//! the codec owns the wire shapes and decoders; this crate owns the
//! connection-driving client.
//!
//! See `docs/crates/rizer-system-info-blocking.md` for full scope.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-blocking` (also layer 5) per ADR 0009.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::SystemInfoClient;
pub use error::SystemInfoClientError;
pub use rizer_erldist_blocking::Adapter;

// Re-export the sans-io sibling's typed shapes per ADR 0017's API-
// stability commitment: the surface matches the pre-split
// `rizer-system-info`.
pub use rizer_system_info::{
    BuildKind, EmuFlavor, ErrorKey, MemorySnapshot, MemoryType, MicrostateAccountingAction,
    MultiSchedulingBlockState, MultiSchedulingState, NodeFilter, NodeInfo, NodeTypeInfo,
    NodesInfoOptions, RpcEnvelope, SchedulerWallTime, StatisticsKey, StatisticsValue, SystemFlag,
    SystemFlagPrevious, SystemInfo, SystemInfoError, SystemInfoKey, SystemInfoValue,
    TermDescription, TimeOffset, TimeWarpMode,
};

// Re-export upstream dist / connection types consumers compose with.
pub use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_blocking::ConnectOptions;
