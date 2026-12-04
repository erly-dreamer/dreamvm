//! Typed request and reply shapes for the VM-wide OTP introspection
//! BIFs: `erlang:system_info/1`, `erlang:statistics/1`,
//! `erlang:memory/0,1`, `erlang:nodes/0,1,2`, and
//! `erlang:system_flag/2`.
//!
//! Encodes each call as an Erlang term and decodes the typed reply.
//! Pure functions over [`erly_etf::Term`]; no I/O, no connection
//! management. To query a live node, use `system_info::blocking::SystemInfoClient`
//! with the `blocking` feature or `system_info::tokio::SystemInfoTokioClient`
//! with the `tokio` feature.
//!
//! ## Quick start
//!
//! ```
//! use erly_inspect::system_info::{SystemInfoKey, encode_system_info_call};
//! use erly_symbols::Atom;
//!
//! let call = encode_system_info_call(SystemInfoKey::OtpRelease);
//!
//! // `call` is an `RpcEnvelope` with module=erlang, function=system_info.
//! // Hand it to your RPC driver; feed the reply back through
//! // `parse_system_info_reply`.
//! assert_eq!(call.module, Atom::known("erlang"));
//! assert_eq!(call.function, Atom::known("system_info"));
//! ```
//!
//! Heap limits use the same typed codec, including OTP's map options:
//!
//! ```
//! use erly_inspect::system_info::{
//!     MaxHeapSize, MaxHeapSizeOptions, SystemFlag, encode_system_flag_call,
//! };
//!
//! let mut options = MaxHeapSizeOptions::new(1_000_000);
//! options.kill = Some(true);
//! options.error_logger = Some(false);
//! let call = encode_system_flag_call(&SystemFlag::MaxHeapSize(
//!     MaxHeapSize::Options(options),
//! )).unwrap();
//!
//! assert_eq!(call.label, "erlang:system_flag");
//! ```
//!
//! ## Background
//!
//! OTP exposes VM-wide state through a small family of BIFs.
//! `erlang:system_info/1` takes an atom key (`schedulers`,
//! `otp_release`, `process_count`, ...) and returns the matching value.
//! `statistics/1` returns runtime counters (reductions, run-queue
//! length, GC stats). `memory/0,1` returns per-category byte counts.
//! `nodes/0,1,2` lists connected peers. `system_flag/2` mutates a
//! runtime setting and returns its previous value.
//!
//! If you are coming from Rust and have not worked with OTP: a *BIF* is
//! a built-in function implemented in the VM rather than in Erlang
//! source. This crate wraps a BIF family as typed encode/decode
//! functions over [`erly_etf::Term`], roughly the BEAM analogue of a
//! typed serde adapter.
//!
//! **Sans-io** means these are pure functions. You call `encode_*` to
//! build the wire term, send it through whatever transport you use, and
//! pass the reply term to `parse_*` for a typed result. The codec does
//! not own a socket or a runtime.
//!
//! ## Main entry points
//!
//! **Encoding** (build call terms):
//! - [`encode_system_info_call`], [`encode_statistics_call`],
//!   [`encode_memory_call`], [`encode_memory_one_call`],
//!   [`encode_nodes_call`], [`encode_nodes_filtered_call`],
//!   [`encode_nodes_with_info_call`], [`encode_system_flag_call`].
//!
//! **Decoding** (parse reply terms):
//! - [`parse_system_info_reply`], [`parse_statistics_reply`],
//!   [`parse_memory_reply`], [`parse_memory_one_reply`],
//!   [`parse_nodes_reply`], [`parse_nodes_with_info_reply`],
//!   [`parse_system_flag_reply`].
//! - [`apply_system_info_value`] folds a decoded value into a
//!   [`SystemInfo`] struct for multi-key aggregation.
//!
//! **Keys and flags**: [`SystemInfoKey`], [`StatisticsKey`],
//! [`MemoryType`], [`NodeFilter`], [`NodesInfoOptions`], [`SystemFlag`],
//! [`MaxHeapSize`], [`MaxHeapSizeOptions`].
//!
//! **Typed replies**: [`SystemInfoValue`], [`SystemInfo`], [`OsType`],
//! [`OsVersion`], [`Endianness`], [`StatisticsValue`],
//! [`MemorySnapshot`], [`NodeInfo`], [`SystemFlagPrevious`], and
//! [`MaxHeapSizeSettings`].
//!
//! **Errors**: [`SystemInfoError`] carries typed failures including
//! `BadRpc` (the peer's RPC layer returned an error), `UnexpectedReply`
//! (the reply did not match the expected shape), and `DecodeKey` for
//! specific field mismatches. `BadRpc` retains the peer's reason term
//! verbatim without rebuilding its nested storage.
//!
//! ## Runtime stance
//!
//! BIF codecs, `parse_cpu_list`, `CpuTopology::from_sysfs_entries`, and
//! `validate_*_cpu_topology_term` are sans-io pure functions over
//! [`erly_etf::Term`] and slices, with no connection management, no
//! threads, and no logging. The optional host-discovery helpers
//! ([`detect_cpu_topology`], [`detect_from_sysfs_root`], and
//! [`detected_cpu_topology`]) read Linux sysfs files synchronously via
//! `std::fs`. Use [`detect_cpu_topology`] for a fresh local probe. To
//! request a CPU information refresh from a live OTP node, call
//! `client.system_info(SystemInfoKey::UpdateCpuInfo)`. Await the call when
//! using the Tokio client.
pub mod cpu_topology;
mod decoding;
mod encoding;
mod error;
mod keys;
mod types;

pub use cpu_topology::{
    CpuCoord, CpuTermShape, CpuTopology, InvalidCpuTopology, MAX_LOGICAL_CPU_ID,
    SCHEDULER_BIND_TYPES, SchedulerBindType, SysfsCpuEntry, detect_cpu_topology,
    detect_from_sysfs_root, detected_cpu_topology, parse_cpu_list, scheduler_bind_type_index,
    validate_cpu_topology_term, validate_internal_cpu_topology_term,
};

#[cfg(any(feature = "blocking", feature = "tokio"))]
pub(crate) use decoding::describe_u64;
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
    CpuTopologyVariant, MaxHeapSize, MaxHeapSizeOptions, MaxHeapSizeSettings, MemoryType,
    MicrostateAccountingAction, MultiSchedulingBlockState, MultiSchedulingState, NodeFilter,
    NodesInfoOptions, StatisticsKey, SystemFlag, SystemFlagPrevious, SystemInfoKey,
};
pub use types::{
    BuildKind, DynamicTrace, EmuFlavor, Endianness, MemorySnapshot, MultiSchedulingStatus,
    NodeInfo, NodeTypeInfo, OsFamily, OsType, OsVersion, SchedulerWallTime, SequentialTracer, Snif,
    StatisticsValue, SystemInfo, SystemInfoValue, SystemLogger, TimeOffset, TimeWarpMode,
};

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
pub use erly_etf::Term;
pub use erly_symbols::{Atom, NodeName, Pid, Port};

#[cfg(feature = "blocking")]
pub mod blocking;
pub mod calls;
#[cfg(feature = "tokio")]
pub mod tokio;
