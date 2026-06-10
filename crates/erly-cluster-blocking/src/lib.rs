//! Connection-owning blocking client for BEAM-cluster introspection.
//!
//! Pairs with the sans-io aggregator [`erly_cluster`] per ADR 0017.
//! [`ClusterClient`] owns the dist adapter and `Rpc` state machine; each
//! method constructs a short-lived [`erly_cluster::Session`] over
//! `&mut self`'s borrows and delegates the full verb pipeline.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_cluster_blocking::{ClusterClient, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole};
//! use erly_symbols::NodeName;
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let mut client = ClusterClient::connect(&local, &peer, "cookie", &ConnectOptions::default()).unwrap();
//!
//! let pids = client.process_list().unwrap();
//! eprintln!("{} processes", pids.len());
//!
//! client.close();
//! ```
//!
//! See `docs/crates/erly-cluster-blocking.md` for scope, DoD, and design notes.
//!
//! Layer 7 per `crates/xtask/src/main.rs::layer_map`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
pub mod error;

pub use client::{ClusterClient, DEFAULT_TIMEOUT};
pub use error::ClusterClientError;

// Re-export the Adapter trait (canonical from erly-erldist) so consumers
// parameterised on `ClusterClient<A>` can name the bound without an extra dep.
pub use erly_erldist_blocking::Adapter;

// Re-export the dist / connection types consumers compose with.
pub use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_blocking::ConnectOptions;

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
