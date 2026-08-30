//! Connect, accept, and route Erlang distribution traffic for a DREAM node.
//!
//! [`DistClient`] dials outbound peers and [`DistServer`] accepts inbound
//! connections; both run the OTP distribution handshake over plain TCP or TLS
//! and hand back a [`PeerConnection`]. The peer connection drives per-message
//! sends, decodes inbound traffic into DREAM events via
//! [`collect_dist_events`], and keeps the per-connection state needed for
//! links, monitors, output backpressure, and VM-local I/O accounting.
//!
//! Most application authors do not use this crate directly. The application
//! API called `Node` is provided by `dreamvm-native` and is obtained from
//! `Vm::node()`. `dreamvm-distribution` is for runtime integrations that
//! also own the listener lifetime, peer pool, reconnect policy, and ordered
//! shutdown. The stock `dreamvm` executable is currently that integration.
//!
//! # Example
//!
//! Build a client and dial one peer. The handshake performs EPMD lookup,
//! cookie authentication, and capability negotiation; on success it returns
//! an established connection you drive directly.
//!
//! ```no_run
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! use std::sync::Arc;
//! use dreamvm_atom_table::AtomTable;
//! use dreamvm_distribution::DistClient;
//! use erly_symbols::NodeName;
//!
//! let atoms = Arc::new(AtomTable::default());
//! let mut client = DistClient::new("dream@localhost", "secret", atoms)?;
//! let peer = NodeName::parse("peer@localhost").expect("valid node name");
//! client.connect(&peer).await?;
//! assert_eq!(client.connection_count(), 1);
//! # Ok(())
//! # }
//! ```
//!
//! # Background: BEAM distribution for a Rust reader
//!
//! BEAM nodes talk to each other over the *distribution protocol*: a framed
//! TCP (or TLS) connection that opens with a handshake, authenticates with a
//! shared *cookie*, negotiates capability flags (collectively `dflags`), then
//! exchanges *control messages* that carry process-to-process sends, link and
//! monitor signals, distributed spawn, and exit propagation. A peer is named
//! by its full node name (`name@host`) plus an incarnation *creation* counter
//! assigned by EPMD so a restarted node is distinguishable from its prior
//! self. EPMD (the Erlang Port Mapper Daemon) is the side service a node
//! registers with to publish its listen port; other nodes resolve a peer name
//! to a port through it. DREAM participates as a real BEAM node: a peer
//! cannot tell a DREAM node from an OTP one on the wire.
//!
//! # Main entry points
//!
//! - [`DistClient`] / [`DistServer`]: build outbound and inbound connections.
//! - [`PeerConnection`]: the established per-peer handle for sends, polls,
//!   link/monitor tables, and the `+zdbbl` output back-pressure queue.
//! - [`DistTransport`] / [`DistListenerHandle`]: transport-blind wrappers over
//!   the plain and TLS erly listeners and connections.
//! - [`collect_dist_events`] / [`apply_events_to_table`]: decode an inbound
//!   wire message into a DREAM event and apply a batch of events to a
//!   `ProcessTable`.
//!
//! Local pids, ports, and refs retain their VM identity domain and project its
//! current node incarnation directly when encoded; distribution does not
//! infer local ownership from visible node text.
//! - [`DistTlsConfig`] / [`PeerVerifyMode`]: build the mutual- or one-way-TLS
//!   rustls configuration for the `-proto_dist inet_tls` equivalent.
//!
//! # Related crates
//!
//! The distribution protocol, ETF codec, and TLS plumbing come from the
//! [`erly-erldist`](https://docs.rs/erly-erldist) and `erly-erldist-tokio`
//! family of crates; DREAM wraps those primitives and is not a fork. Identity
//! types (`NodeName`, `Atom`, `Pid`, `Ref`) come from `erly-symbols`.
//! `dreamvm-node` composes this crate into a full node coordinator and
//! `dreamvm-native` exposes the application-facing `Node` API.
//!
//! # Runtime stance
//!
//! The crate is asynchronous and expects the caller to provide a Tokio
//! runtime; it does not create an executor or scheduler thread. It owns no
//! listener accept loop, peer topology, reconnect cadence, or mailbox
//! delivery; those concerns live in `dreamvm-node` and the scheduler. TLS
//! distribution is gated by constructing a [`DistClient`] or [`DistServer`]
//! with [`DistTlsConfig`]; the default transport is plaintext TCP.

pub mod client;
pub mod cn_san_verifier;
pub mod dist_link_table;
pub mod dist_out_queue;
pub mod error;
pub mod router;
pub mod server;
pub mod term_conv;
pub mod tls_config;
pub mod transport;

pub use client::{DistClient, NodeDownCause, PeerConnection, PollOutcome};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use client::{SelectedPreparedSendCommitFailure, SelectedPreparedSpawnReplyCommitFailure};
pub use dist_link_table::{
    DistLinkTable, DistLocalMonitorEntry, DistLocalMonitorRecipient, DistLocalMonitorTable,
    DistMonitorTable,
};
pub use dist_out_queue::{DEFAULT_DIST_BUF_BUSY_LIMIT, DistOutQueue, DistOutQueueShared};
pub use dreamvm_process::DistSpawnReplyAction;
pub use error::DistError;
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use router::{ApplyOutcome, apply_events_to_table};
pub use router::{collect_dist_events, collect_dist_events_for_recipient};
pub use server::DistServer;
pub use tls_config::{DistTlsConfig, PeerVerifyMode};
pub use transport::{DistListenerHandle, DistTransport};
