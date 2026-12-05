//! Async tokio client for BEAM cluster introspection.
//!
//! Connect to a remote BEAM node over the Erlang distribution protocol and
//! query its live state asynchronously: processes, applications, ETS tables,
//! system info, memory, supervision trees, loaded code, and the distribution
//! layer itself. Each method is an `async` round-trip that returns a typed
//! reply, driven over a tokio dist adapter.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::cluster::tokio::{
//!     ClusterTokioClient, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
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
//! let client = ClusterTokioClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).await?;
//!
//! let pids = client.process_list().await?;
//! eprintln!("{} processes", pids.len());
//!
//! client.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! This crate is the async sibling in the cluster family. The sans-io codec
//! ([`crate::cluster`]) owns the wire shapes and reply parsers; this crate
//! owns the connection lifecycle and the async request/reply round-trip. You
//! call [`ClusterTokioClient::connect`], `await` methods, and get typed
//! values back without hand-assembling RPC envelopes.
//!
//! If you are coming from the BEAM side: this is like calling
//! `rpc:call(Node, erlang, processes, [])` from inside a GenServer, where
//! the caller's process is free to handle other messages while the RPC is
//! in flight, except the reply is typed (`Vec<Pid>` rather than a raw
//! list).
//!
//! If you need blocking rather than async, use `erly_inspect::cluster::blocking`. If
//! you need full protocol control (custom transport, pooling, etc.), use
//! the [`crate::cluster`] codec directly.
//!
//! ## Main entry points
//!
//! - [`ClusterTokioClient`] - the async client handle. Construct via
//!   [`ClusterTokioClient::connect`] (standalone) or
//!   [`ClusterTokioClient::with_adapter`] (pre-existing transport).
//! - **Process verbs** (all `async`): `process_list`, `process_info`,
//!   `registered`, `whereis`, `is_alive`.
//! - **Application verbs**: `which_applications`, `loaded_applications`,
//!   `supervision_tree`, `application_master`, `application_master_child`,
//!   `count_children`.
//! - **ETS verbs**: `ets_all`, `ets_info`, `ets_fixed`, `ets_fixation`,
//!   `ets_first_keys`.
//! - **System verbs**: `system_info_one`, `memory`, `statistics`,
//!   `schedulers_online`, `nodes`, `nodes_filtered`, `nodes_connected`,
//!   `system_flag`.
//! - **Code verbs**: `code_all_loaded`, `code_which`, `code_module_status_all`.
//! - **Distribution verbs**: `net_kernel_state`, `peer_node_name`,
//!   `net_ticktime`.
//! - **Global verbs**: `globally_registered_names`, `whereis_globally`.
//! - `probe` - zero-side-effect liveness check.
//! - `close` - async shutdown.
//! - `set_timeout` - per-RPC timeout control.
//!
//! The codec types are re-exported so you do not need a separate
//! `erly_inspect::cluster` dependency for the common cases.
//!
//! ## Related crates
//!
//! - `erly_inspect::cluster` - the sans-io codec. Use directly if you drive your own
//!   transport.
//! - `erly_inspect::cluster::blocking` - blocking sibling with the same API shape.
//!
//! ## Runtime stance
//!
//! Tokio. The client holds the dist adapter and RPC correlation state
//! behind a `tokio::sync::Mutex`; each `async` method drives its round
//! trips inline and takes `&self`, so the handle is reused across calls.
//! Most verbs are a single round-trip; `ets_first_keys` sends a companion
//! probe before its query. Concurrent calls on one client serialize on
//! the mutex. Methods return a typed error on timeout, node-down, or an
//! unexpected reply shape. Default per-call timeout is 5s; override with
//! `set_timeout`.
pub mod client;
pub mod error;

pub use client::{ClusterTokioClient, DEFAULT_TIMEOUT};
pub use error::{ClusterTokioClientError, map_session_error};

// Re-export the AsyncAdapter trait so callers parameterised on
// `ClusterTokioClient<A>` can name the bound without an extra dep.
pub use crate::deps::erly_erldist::AsyncAdapter;

// Re-export dist / connection types callers compose with.
// `DistConnection` is the default adapter of `ClusterTokioClient<A>`, so
// a caller storing the value `connect` returns has to spell it;
// `DistTokioError` and `NodeDownReason` are carried by
// `ClusterTokioClientError::{Connect, Cluster, NodeDown}`.
pub use crate::deps::erly_erldist::{
    DFlags, HandshakeIdentity, HandshakeRole, NodeDownReason, PeerInfo,
};
pub use crate::deps::erly_erldist_tokio::{ConnectOptions, DistConnection, DistTokioError};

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
