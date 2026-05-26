//! Connection-owning blocking client for BEAM-cluster introspection.
//!
//! Pairs with the sans-io aggregator [`rizer_cluster`] per ADR 0017.
//! [`ClusterClient`] owns the dist adapter and `Rpc` state machine; each
//! method constructs a short-lived [`rizer_cluster::Session`] over
//! `&mut self`'s borrows and delegates the full verb pipeline.
//!
//! ## Quick start
//!
//! ```no_run
//! use rizer_cluster_blocking::{ClusterClient, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole};
//! use rizer_symbols::NodeName;
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("rizer@127.0.0.1").unwrap(),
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
//! See `docs/crates/rizer-cluster-blocking.md` for scope, DoD, and design notes.
//!
//! Layer 7 per `crates/xtask/src/main.rs::layer_map`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
pub mod error;

pub use client::{ClusterClient, DEFAULT_TIMEOUT};
pub use error::ClusterClientError;

// Re-export the Adapter trait (canonical from rizer-erldist) so consumers
// parameterised on `ClusterClient<A>` can name the bound without an extra dep.
pub use rizer_erldist_blocking::Adapter;

// Re-export the dist / connection types consumers compose with.
pub use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_blocking::ConnectOptions;

// Re-export typed reply shapes from rizer-cluster so consumers need only
// one dep for the live client and its result types.
pub use rizer_cluster::app::{
    ApplicationEntry, ChildCounts, ChildKind, ChildModules, ChildSpec, ChildState, SupervisionTree,
    SupervisorRef,
};
pub use rizer_cluster::code::{ModuleEntry, ModuleSource, ModuleStatus};
pub use rizer_cluster::ets::{
    EtsFixation, EtsInfo, EtsInfoKey, EtsInfoKeys, EtsProtection, EtsTableId, EtsType,
    EtsWriteConcurrency,
};
pub use rizer_cluster::process::{
    BinaryRef, DictionaryEntry, GarbageCollection, Item as ProcessInfoItem, LastCalls, LinkTarget,
    MaxHeapSize, MessageQueueData, Mfa, MfaLocation, MonitorBy, MonitorTarget, ProcessInfo,
    ProcessInfoKeys, ProcessPriority, ProcessStatus, RegisteredEntry, StackFrame, StackFrameArity,
    Suspending,
};
pub use rizer_cluster::system::{
    BuildKind, EmuFlavor, MemorySnapshot, NodeFilter, NodeInfo, NodeTypeInfo, SchedulerWallTime,
    StatisticsKey, StatisticsValue, SystemFlag, SystemFlagPrevious, SystemInfo, SystemInfoKey,
    SystemInfoValue, TimeOffset, TimeWarpMode,
};
pub use rizer_cluster::{ClusterError, ReplyParseError, SessionError, TermDescription};

// Re-export net_kernel types surfaced by net_kernel_state() and net_ticktime().
pub use rizer_net_kernel::{DistState, NameDomain, NameType, NetTicktime, StartedKind};
