//! Async tokio client for OTP VM-wide introspection BIFs.
//!
//! Connects to a BEAM node over the Erlang distribution protocol and
//! calls `erlang:system_info/1`, `erlang:statistics/1`,
//! `erlang:memory/0,1`, `erlang:nodes/0,1,2`, and
//! `erlang:system_flag/2` with typed results. Each method is an
//! `async fn` driven over a tokio dist adapter.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::system_info::tokio::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//!     SystemInfoTokioClient, SystemInfoKey,
//! };
//! use erly_symbols::NodeName;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//!
//! let mut client = SystemInfoTokioClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).await?;
//!
//! let value = client.system_info(SystemInfoKey::SchedulersOnline).await?;
//! eprintln!("schedulers online: {:?}", value);
//!
//! let mem = client.memory().await?;
//! eprintln!("total memory: {:?}", mem.total);
//!
//! let nodes = client.nodes().await?;
//! eprintln!("connected nodes: {:?}", nodes);
//!
//! client.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! This crate mirrors `erly-system-info-blocking` method-for-method.
//! The difference is runtime: the blocking client owns a thread and
//! blocks on each call; this client drives the same codec over a tokio
//! task and awaits each call. Use this when your application is already
//! tokio-based and you want non-blocking VM introspection.
//!
//! If you are coming from the BEAM side: this is like calling
//! `rpc:call(Node, erlang, system_info, [schedulers_online])` from
//! inside a GenServer, where the caller's process is free to handle
//! other messages while the RPC is in flight.
//!
//! ## Main entry points
//!
//! - [`SystemInfoTokioClient`] - the async client handle. Construct via
//!   [`SystemInfoTokioClient::connect`] (standalone) or
//!   [`SystemInfoTokioClient::with_adapter`] (pre-existing transport).
//! - **Query methods** (all `async`): `system_info`, `system_info_many`,
//!   `statistics`, `memory`, `memory_one`, `nodes`, `nodes_filtered`,
//!   `nodes_with_info`.
//! - **Mutation methods** (all `async`): `system_flag`.
//! - **Convenience**: `schedulers_online`.
//! - `close` - async shutdown.
//!
//! The codec types are re-exported from [`crate::system_info`] so you do
//! not need a separate dependency for the common cases.
//!
//! ## Related crates
//!
//! - `erly-system-info-blocking` - blocking sibling with the same API.
//! - `erly-system-info` - the sans-io codec shared by both clients.
//!
//! ## Runtime stance
//!
//! Tokio. The client drives a per-peer background task. All public
//! async methods are cancellation-safe: dropping the future leaves the
//! client state consistent, though a cancellation mid-call may leave
//! the peer with an in-flight request that will eventually time out.
pub mod client;
pub mod error;

pub use client::SystemInfoTokioClient;
pub use error::SystemInfoTokioClientError;

// Re-export the sans-io sibling's typed shapes per ADR 0017's API-stability
// commitment: the surface matches the pre-split `erly-system-info`.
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
pub use crate::deps::erly_erldist::{
    AsyncAdapter, DFlags, HandshakeIdentity, HandshakeRole, PeerInfo,
};
pub use crate::deps::erly_erldist_tokio::{ConnectOptions, DistTokioError};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use crate::deps::erly_rpc::{Rpc, ZeroCreation};
pub use erly_etf::Term;
pub use erly_symbols::NodeName;

// Re-export `ShutdownResult` and `ClosedReason` so callers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use crate::deps::erly_rpc_tokio::{ClosedReason, ShutdownResult};

// Re-export `SpawnNotNegotiated` so callers pattern-matching
// `SpawnNotNegotiated(_)` can name the type without adding `erly-rpc` as a
// direct dep.
pub use crate::deps::erly_rpc::SpawnNotNegotiated;
