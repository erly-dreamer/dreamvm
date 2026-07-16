//! Erlang distribution connections and wire routing for DREAM.
//!
//! This crate connects to and accepts OTP distribution peers over plain TCP or
//! TLS. It converts DREAM terms to and from ETF, maps distribution control
//! messages onto scheduler-facing events, and keeps the per-connection state
//! needed for links, monitors, output backpressure, and VM-local I/O accounting.
//!
//! [`DistClient`] and [`DistServer`] establish connections. Their
//! `connect_peer` and `accept_peer` operations return a [`PeerConnection`] for
//! the caller to place in its own peer pool. [`collect_dist_events`] is the
//! normal runtime path for decoding traffic without giving this layer mutable
//! access to a VM's process table.
//!
//! # Ownership
//!
//! This is a wire and connection-primitives crate. `dreamvm-node` owns EPMD
//! service policy, listener lifetime, the accept task, peer topology, reconnect,
//! and ordered shutdown. The scheduler and process crates own mailbox wakeups,
//! process exits, and application of the events produced here.
//!
//! # Compatibility
//!
//! Live tests exercise both handshake roles against the `mise.toml`-pinned OTP
//! runtime. Deterministic ETF behavior uses exact round-trip oracles; random
//! handshake challenges are checked with real peers rather than a fabricated
//! byte transcript.
//!
//! See `docs/crates/dreamvm-distribution.md` for the maintained scope and
//! compatibility invariants.

pub mod client;
pub mod cn_san_verifier;
pub mod dist_link_table;
pub mod dist_out_queue;
pub mod error;
pub mod local_identity;
pub mod router;
pub mod server;
pub mod term_conv;
pub mod tls_config;
pub mod transport;

pub use client::{DistClient, NodeDownCause, PeerConnection, PollOutcome};
pub use dist_link_table::{
    DistLinkTable, DistLocalMonitorEntry, DistLocalMonitorRecipient, DistLocalMonitorTable,
    DistMonitorTable,
};
pub use dist_out_queue::{DEFAULT_DIST_BUF_BUSY_LIMIT, DistOutQueue, DistOutQueueShared};
pub use dreamvm_process::DistSpawnReplyAction;
pub use error::DistError;
pub use local_identity::LocalNodeIdentity;
pub use router::{
    ApplyOutcome, RouteOutcome, apply_events_to_table, collect_dist_events,
    collect_dist_events_for_recipient, route_message,
};
pub use server::DistServer;
pub use tls_config::{DistTlsConfig, PeerVerifyMode};
pub use transport::{DistListenerHandle, DistTransport};
