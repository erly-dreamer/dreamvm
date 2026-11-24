//! Blocking client for OTP VM-wide introspection BIFs.
//!
//! Connects to a BEAM node over the Erlang distribution protocol and
//! calls `erlang:system_info/1`, `erlang:statistics/1`,
//! `erlang:memory/0,1`, `erlang:nodes/0,1,2`, and
//! `erlang:system_flag/2` with typed results. Owns the dist
//! connection; each method is a synchronous round-trip.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::system_info::blocking::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//!     SystemInfoClient, SystemInfoKey,
//! };
//! use erly_symbols::NodeName;
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//!
//! let mut client = SystemInfoClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).unwrap();
//!
//! let value = client.system_info(SystemInfoKey::SchedulersOnline).unwrap();
//! eprintln!("schedulers online: {:?}", value);
//!
//! let mem = client.memory().unwrap();
//! eprintln!("total memory: {:?}", mem.total);
//!
//! let nodes = client.nodes().unwrap();
//! eprintln!("connected nodes: {:?}", nodes);
//!
//! client.close();
//! ```
//!
//! ## Background
//!
//! This crate is the blocking sibling in the system-info family. The
//! sans-io codec ([`crate::system_info`]) owns the wire shapes and reply
//! parsers; this crate owns the connection lifecycle and the
//! request/reply round-trip. You call [`SystemInfoClient::connect`],
//! invoke methods, and get typed values back without hand-assembling
//! RPC envelopes.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of
//! calling `rpc:call(Node, erlang, system_info, [schedulers_online])`
//! from an Erlang shell, except the reply is typed (a
//! [`SystemInfoValue`] enum rather than a raw term).
//!
//! If you need async rather than blocking, use
//! `erly-system-info-tokio`. If you need full protocol control (custom
//! transport, pooling, etc.), use the [`crate::system_info`] codec
//! directly.
//!
//! ## Main entry points
//!
//! - [`SystemInfoClient`] - the client handle. Construct via
//!   [`SystemInfoClient::connect`] (standalone) or
//!   [`SystemInfoClient::with_adapter`] (pre-existing transport).
//! - **Query methods**: `system_info`, `system_info_many`, `statistics`,
//!   `memory`, `memory_one`, `nodes`, `nodes_filtered`,
//!   `nodes_with_info`, `nodes_with_info_iter`.
//! - **Mutation methods**: `system_flag`.
//! - **Convenience**: `schedulers_online`.
//! - `close` - shuts down the connection.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! The codec types ([`crate::system_info::SystemInfoKey`],
//! [`SystemInfoValue`], [`MemorySnapshot`], etc.) are re-exported so
//! you do not need a separate `erly-system-info` dependency for the
//! common cases.
//!
//! ## Related crates
//!
//! - `erly-system-info` - the sans-io codec. Use directly if you drive
//!   your own transport.
//! - `erly-system-info-tokio` - async tokio sibling with the same API
//!   shape.
//!
//! ## Runtime stance
//!
//! Blocking. The client owns a TCP connection thread. Each method call
//! blocks until the reply arrives or the configured timeout expires.
//! [`SystemInfoClient`] is not `Clone`; share it via `Arc<Mutex<>>` if
//! multiple callers need access.
mod client;
mod error;

pub use crate::deps::erly_erldist_blocking::Adapter;
pub use client::{NodesWithInfoIter, SystemInfoClient};
pub use error::SystemInfoClientError;

// Re-export the sans-io sibling's typed shapes per ADR 0017's API-
// stability commitment: the surface matches the pre-split
// `erly-system-info`.
//
// Four of these are reachable only one step in, as payloads of a type
// the client's own signatures name. `CpuTopologyVariant` is the payload
// of `SystemInfoKey::CpuTopologyVariant`, so a caller cannot build that
// key -- and cannot call `system_info` with it -- without naming the
// type. `DynamicTrace`, `MultiSchedulingStatus` and `SystemLogger` are
// payloads of `SystemInfoValue` variants and fields of the `SystemInfo`
// struct `system_info_many` returns.
pub use crate::system_info::{
    BuildKind, CpuTopologyVariant, DynamicTrace, EmuFlavor, Endianness, ErrorKey, MaxHeapSize,
    MaxHeapSizeOptions, MaxHeapSizeSettings, MemorySnapshot, MemoryType,
    MicrostateAccountingAction, MultiSchedulingBlockState, MultiSchedulingState,
    MultiSchedulingStatus, NodeFilter, NodeInfo, NodeTypeInfo, NodesInfoOptions, OsFamily, OsType,
    OsVersion, SchedulerWallTime, SequentialTracer, Snif, StatisticsKey, StatisticsValue,
    SystemFlag, SystemFlagPrevious, SystemInfo, SystemInfoError, SystemInfoKey, SystemInfoValue,
    SystemLogger, TermDescription, TimeOffset, TimeWarpMode,
};

// Re-export upstream dist / connection types callers compose with.
pub use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use crate::deps::erly_erldist_blocking::{ConnectOptions, DistBlockingError, DistConnection};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use crate::deps::erly_rpc::{Rpc, ZeroCreation};
pub use erly_etf::Term;
pub use erly_symbols::NodeName;
