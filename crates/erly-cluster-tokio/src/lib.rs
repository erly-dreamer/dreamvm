//! Async tokio client for BEAM-cluster introspection.
//!
//! The async counterpart of `erly-cluster-blocking`. Unlike most `-tokio`
//! crates, `ClusterTokioClient` rolls its own async drive loop instead of
//! wrapping `AsyncClient` -- the cluster codec returns
//! `(PendingId, DistMessage, ReplyParser<T>)` triples rather than
//! `RpcEnvelope`s, so the `AsyncClient` slot would not fit cleanly.
//! See `src/client.rs` module doc for the full rationale.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_cluster_tokio::{ClusterTokioClient, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole};
//! use erly_symbols::NodeName;
//!
//! #[tokio::main]
//! async fn main() {
//!     let local = HandshakeIdentity::new(
//!         NodeName::parse("erly@127.0.0.1").unwrap(),
//!         1,
//!         HandshakeRole::Initiator,
//!         DFlags::default(),
//!     );
//!     let peer = NodeName::parse("target@127.0.0.1").unwrap();
//!     let client = ClusterTokioClient::connect(&local, &peer, "cookie", &ConnectOptions::default()).await.unwrap();
//!
//!     let pids = client.process_list().await.unwrap();
//!     eprintln!("{} processes", pids.len());
//!
//!     client.close().await;
//! }
//! ```
//!
//! See `docs/crates/erly-cluster-tokio.md` for scope, DoD, and design notes.
//!
//! Layer 7 per `crates/xtask/src/main.rs::layer_map`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod client;
pub mod error;

pub use client::{ClusterTokioClient, DEFAULT_TIMEOUT};
pub use error::{ClusterTokioClientError, map_session_error};

// Re-export the AsyncAdapter trait so consumers parameterised on
// `ClusterTokioClient<A>` can name the bound without an extra dep.
pub use erly_erldist::AsyncAdapter;

// Re-export dist / connection types consumers compose with.
pub use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_tokio::ConnectOptions;

// Re-export typed reply shapes from erly-cluster so consumers need only
// one dep for the live client and its result types.
pub use erly_cluster::app::{
    ApplicationEntry, ChildCounts, ChildKind, ChildModules, ChildSpec, ChildState, SupervisionTree,
    SupervisorRef,
};
pub use erly_cluster::code::{ModuleEntry, ModuleSource, ModuleStatus};
pub use erly_cluster::ets::{
    EtsFixation, EtsInfo, EtsInfoKey, EtsInfoKeys, EtsProtection, EtsTableId, EtsType,
    EtsWriteConcurrency,
};
pub use erly_cluster::process::{
    BinaryRef, DictionaryEntry, GarbageCollection, Item as ProcessInfoItem, LastCalls, LinkTarget,
    MaxHeapSize, MessageQueueData, Mfa, MfaLocation, MonitorBy, MonitorTarget, ProcessInfo,
    ProcessInfoKeys, ProcessPriority, ProcessStatus, RegisteredEntry, StackFrame, StackFrameArity,
    Suspending, WhereisTarget,
};
pub use erly_cluster::system::{
    BuildKind, EmuFlavor, MemorySnapshot, NodeFilter, NodeInfo, NodeTypeInfo, SchedulerWallTime,
    StatisticsKey, StatisticsValue, SystemFlag, SystemFlagPrevious, SystemInfo, SystemInfoKey,
    SystemInfoValue, TimeOffset, TimeWarpMode,
};
pub use erly_cluster::{ClusterError, ReplyParseError, SessionError, TermDescription};

// Re-export the canonical identity types surfaced by the cluster API:
// `NodeName` from `nodes()` / `nodes_filtered()`, `Term` from
// `globally_registered_names()` / `whereis_globally()`, etc. Consumers
// composing on these methods do not need a direct dep on `erly-symbols`
// or `erly-etf`.
pub use erly_etf::Term;
pub use erly_symbols::NodeName;

// Re-export net_kernel types surfaced by net_kernel_state(), net_ticktime(),
// and peer_node_name(). The peer-name enum (Named | Ignored) is aliased
// to `KernelNodeName` so it does not collide with the canonical
// `erly_symbols::NodeName` identity type above.
pub use erly_net_kernel::{
    DistState, NameDomain, NameType, NetTicktime, NodeName as KernelNodeName, StartedKind,
};
