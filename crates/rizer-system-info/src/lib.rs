//! Sans-io codec for `erlang:system_info/1`, `erlang:statistics/1`,
//! `erlang:memory/0,1`, `erlang:nodes/0,1,2`, and `erlang:system_flag/2`.
//!
//! This crate owns the wire encoders, reply decoders, typed key
//! enums, and typed reply shapes for the VM-wide introspection BIFs.
//! No I/O, no `Adapter`, no connection management. The live client
//! lives in `rizer-system-info-blocking` (ADR 0017's sans-io / -live
//! pair).
//!
//! See `docs/crates/rizer-system-info.md` for full scope,
//! behavioural guarantees, performance budget, and test strategy.
//!
//! Layer 4 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-rpc` per ADR 0009. Sans-io per ADR 0002.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod decoding;
mod encoding;
mod error;
mod keys;
mod types;

pub use decoding::{
    apply_system_info_value, parse_memory_one_reply, parse_memory_reply, parse_nodes_reply,
    parse_nodes_with_info_reply, parse_statistics_reply, parse_system_flag_reply,
    parse_system_info_reply,
};
pub use encoding::{
    RpcEnvelope, encode_memory_call, encode_memory_one_call, encode_nodes_call,
    encode_nodes_filtered_call, encode_nodes_with_info_call, encode_statistics_call,
    encode_system_flag_call, encode_system_info_call,
};
pub use error::{ErrorKey, SystemInfoError, TermDescription};
pub use keys::{
    CpuTopologyVariant, MemoryType, MicrostateAccountingAction, MultiSchedulingBlockState,
    MultiSchedulingState, NodeFilter, NodesInfoOptions, StatisticsKey, SystemFlag,
    SystemFlagPrevious, SystemInfoKey,
};
pub use types::{
    BuildKind, DynamicTrace, EmuFlavor, MemorySnapshot, MultiSchedulingStatus, NodeInfo,
    NodeTypeInfo, SchedulerWallTime, StatisticsValue, SystemInfo, SystemInfoValue, SystemLogger,
    TimeOffset, TimeWarpMode,
};
