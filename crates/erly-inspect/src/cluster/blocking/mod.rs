//! Blocking client for BEAM cluster introspection.
//!
//! Connect to a remote BEAM node over the Erlang distribution protocol and
//! query its live state: processes, applications, ETS tables, system info,
//! memory, supervision trees, loaded code, and the distribution layer itself.
//! Methods are synchronous; round-trip counts vary by operation. Most verbs
//! perform one RPC round-trip; `system_info` performs one round-trip per
//! requested key, while `ets_info` reads every selected field from a single
//! round-trip.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::cluster::blocking::{
//!     ClusterClient, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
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
//! let mut client = ClusterClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).unwrap();
//!
//! let pids = client.process_list().unwrap();
//! eprintln!("{} processes", pids.len());
//!
//! client.close();
//! ```
//!
//! ## Background
//!
//! This crate is the blocking sibling in the cluster family. The sans-io
//! codec ([`crate::cluster`]) owns the wire shapes, reply parsers, and the
//! [`crate::cluster::Session`] aggregator; this crate owns the connection
//! lifecycle and the request/reply round-trip. You call
//! [`ClusterClient::connect`], invoke methods, and get typed values back
//! without hand-assembling RPC envelopes.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of
//! calling `rpc:call(Node, erlang, processes, [])` (or any of the other
//! introspection BIFs) from an Erlang shell, except the reply is typed
//! (`Vec<Pid>` rather than a raw list).
//!
//! If you need async rather than blocking, use `erly_inspect::cluster::tokio`. If you
//! need full protocol control (custom transport, pooling, etc.), use the
//! [`crate::cluster`] codec directly.
//!
//! ## Main entry points
//!
//! - [`ClusterClient`] - the client handle. Construct via
//!   [`ClusterClient::connect`] (standalone) or
//!   [`ClusterClient::with_adapter`] (pre-existing transport).
//! - **Process verbs**: `process_list`, `process_info`, `registered`,
//!   `whereis`, `is_alive`.
//! - **Application verbs**: `which_applications`, `loaded_applications`,
//!   `supervision_tree`, `application_master`, `application_master_child`,
//!   `count_children`.
//! - **ETS verbs**: `ets_all`, `ets_info`, `ets_fixed`, `ets_fixation`,
//!   `ets_first_keys`.
//! - **System verbs**: `system_info`, `memory`, `statistics`, `nodes`,
//!   `system_flag`.
//! - **Code verbs**: `code_all_loaded`, `code_module_status_all`,
//!   `code_which`.
//! - **Distribution verbs**: `net_kernel_state`, `peer_node_name`,
//!   `net_ticktime`.
//! - **Global verbs**: `globally_registered_names`, `whereis_globally`.
//! - `probe` - zero-side-effect liveness check.
//! - `close` - shuts down the connection.
//! - `set_timeout` - per-RPC timeout control.
//!
//! The codec types are re-exported so callers of this module need not
//! name `erly_inspect::cluster` for the common cases.
//!
//! ## Related modules
//!
//! - `erly_inspect::cluster` - the sans-io codec. Use directly if you drive your own
//!   transport.
//! - `erly_inspect::cluster::tokio` - async tokio sibling with the same API shape.
//!
//! ## Runtime stance
//!
//! Blocking. The client owns a TCP connection thread. Each method call
//! blocks until the reply arrives or the configured timeout expires.
//! [`ClusterClient`] is not `Clone`; share it via `Arc<Mutex<>>` if multiple
//! callers need access.
mod client;
pub mod error;

pub use client::{ClusterClient, DEFAULT_TIMEOUT};
pub use error::ClusterClientError;

// Re-export the Adapter trait (canonical from erly-dist) so callers
// parameterised on `ClusterClient<A>` can name the bound without an extra dep.
pub use crate::deps::erly_erldist_blocking::Adapter;

// Re-export the dist / connection types callers compose with.
// `DistConnection` is the default adapter of `ClusterClient<A>`, so a
// caller storing the value `connect` returns has to spell it;
// `DistBlockingError` and `NodeDownReason` are carried by
// `ClusterClientError::{Connect, Cluster, NodeDown}`.
pub use crate::deps::erly_erldist::{
    DFlags, HandshakeIdentity, HandshakeRole, NodeDownReason, PeerInfo,
};
pub use crate::deps::erly_erldist_blocking::{ConnectOptions, DistBlockingError, DistConnection};

// Re-export typed reply shapes from erly_inspect::cluster so callers need only
// one dep for the live client and its result types.
pub use crate::cluster::app::{
    ApplicationEntry, ChildCounts, ChildKind, ChildModules, ChildSpec, ChildState, SupervisionTree,
    SupervisorRef,
};
pub use crate::cluster::code::{ModuleEntry, ModuleSource, ModuleStatus};
pub use crate::cluster::ets::{
    EtsFixation, EtsInfo, EtsInfoKey, EtsInfoKeys, EtsProtection, EtsTableId, EtsType,
    EtsWriteConcurrency,
};
pub use crate::cluster::process::{
    BinaryRef, DictionaryEntry, GarbageCollection, Item as ProcessInfoItem, LastCalls, LinkTarget,
    MaxHeapSize, MessageQueueData, Mfa, MfaLocation, MonitorBy, MonitorTarget, ProcessInfo,
    ProcessInfoKeys, ProcessPriority, ProcessStatus, RegisteredEntry, StackFrame, StackFrameArity,
    Suspending, WhereisTarget,
};
pub use crate::cluster::system::{
    BuildKind, EmuFlavor, MemorySnapshot, NodeFilter, NodeInfo, NodeTypeInfo, SchedulerWallTime,
    StatisticsKey, StatisticsValue, SystemFlag, SystemFlagPrevious, SystemInfo, SystemInfoKey,
    SystemInfoValue, TimeOffset, TimeWarpMode,
};
pub use crate::cluster::{ClusterError, ReplyParseError, SessionError, TermDescription};

// Re-export the canonical identity types surfaced by the cluster API:
// `NodeName` from `nodes()` / `nodes_filtered()`, `Term` from
// `globally_registered_names()` / `whereis_globally()`, etc. Callers
// composing on these methods do not need a direct dep on `erly-symbols`
// or `erly-etf`.
pub use erly_etf::Term;
pub use erly_symbols::{Atom, NodeName, Pid};

// `with_adapter` takes a caller-built `Rpc`; `ZeroCreation` is what
// `connect` rejects a `creation == 0` identity with.
pub use crate::deps::erly_rpc::{Rpc, ZeroCreation};

// Re-export net_kernel types surfaced by net_kernel_state(), net_ticktime(),
// and peer_node_name(). The peer-name enum is `NodenameOutcome` in the
// codec, distinct from the canonical `erly_symbols::NodeName` identity
// type above.
pub use crate::net_kernel::{
    DistState, NameDomain, NameType, NetTicktime, NodenameOutcome, StartedKind,
};
