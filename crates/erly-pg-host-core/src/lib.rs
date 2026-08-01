//! Server-side `pg` (process groups) scope host for a Rust-side BEAM node.
//!
//! Where `erly-pg` lets a Rust tool *call out* to a remote BEAM node's
//! `pg` module, this crate lets a Rust-side BEAM node *be* the thing
//! that owns a `pg` scope: tracking local process-group membership,
//! broadcasting join/leave deltas to peer scopes, and serving
//! `monitor_scope` / `monitor` subscriptions.
//!
//! ## Quick start
//!
//! The host is generic over [`erly_node_substrate::NodeSubstrate`]: you
//! construct it with your concrete substrate (blocking or tokio) and
//! drive it from your event loop.
//!
//! ```ignore
//! use erly_pg_host_core::PgHost;
//! use erly_symbols::Atom;
//!
//! let scope = Atom::known("my_scope");
//! let mut host = PgHost::with_substrate(&mut substrate, scope)?;
//!
//! // Local membership:
//! host.join(&mut substrate, group, pid)?;
//!
//! // Cross-node overlay (call once at startup):
//! host.enable_peer_broadcast(&mut substrate, &peer_nodes)?;
//!
//! // In the drive loop, when a substrate event arrives:
//! host.handle_event(&mut substrate, event)?;
//! ```
//!
//! The `blocking` and `tokio` sibling crates provide ready-made drive
//! loops. Use this core crate directly only if you have a custom
//! substrate (for example, DREAM).
//!
//! ## Background
//!
//! OTP's `pg` module implements distributed named process groups: a
//! process joins a group under a scope, and any process on any node in
//! the scope can ask for the group's members. Each scope runs a
//! `data_publisher` gen_server per node; those gen_servers discover each
//! other on nodeup, exchange full local snapshots once, and broadcast
//! incremental join/leave deltas afterwards. A subscriber can monitor a
//! single group or the whole scope and receives
//! `{Ref, join | leave, Group, Pids}` messages on every change.
//!
//! If you are coming from Rust and have not worked with BEAM: process
//! groups are roughly a cluster-scoped registry where the values are
//! pids (live process handles) rather than static data. The host owns
//! the local side of that registry plus the cross-node sync that keeps
//! every node's view eventually consistent.
//!
//! **Substrate-generic** means the host logic does not depend on a
//! specific runtime. The [`erly_node_substrate::NodeSubstrate`] trait
//! supplies the primitives the host needs (spawn a local pid, send to a
//! pid, monitor a pid, register a name). The blocking and tokio crates
//! provide concrete substrate implementations; a BYO-runtime caller
//! implements the trait once and gets the `pg` host with no runtime
//! porting effort.
//!
//! ## Main types
//!
//! - [`PgHost`] - the scope host handle. Construct via
//!   [`PgHost::with_substrate`]. Drive via [`PgHost::handle_event`] in
//!   your event loop.
//! - [`PgHostError`] - typed errors from host operations.
//! - [`GroupDelta`] - a single per-group membership delta (pids added
//!   and removed), the unit of cross-node broadcast.
//! - [`PeerMessage`] - the decoded form of an inbound peer-broadcast
//!   protocol message.
//! - [`PeerVersion`] - the protocol version a peer speaks (OTP 29
//!   `data_publisher` form, or the OTP 23-28 legacy `sync` / `join` /
//!   `leave` form).
//! - [`decode_peer_message`] - the pure decoder for inbound protocol
//!   terms.
//! - [`ScopeSnapshot`] - the global membership snapshot returned by
//!   [`PgHost::monitor_scope`].
//!
//! ## Related crates
//!
//! - `erly-pg-host-blocking` - blocking drive loop over
//!   `erly-node-blocking`.
//! - `erly-pg-host-tokio` - async drive loop over `erly-node-tokio`.
//! - `erly-pg` - the client-side codec (queries a *remote* BEAM node's
//!   `pg` module).
//! - `erly-node-substrate` - the runtime abstraction this host is
//!   generic over.
//!
//! ## Runtime stance
//!
//! Substrate-generic. No direct runtime dependency; the host calls
//! `NodeSubstrate` methods for mailbox delivery, process spawning,
//! monitoring, and name registration. Both the OTP 29 `data_publisher`
//! wire form (version 1) and the OTP 23-28 legacy form (version 0) are
//! supported, negotiated per peer at `discover` time. The host owns no
//! task; the caller drives it by feeding substrate events into
//! [`PgHost::handle_event`] from their loop.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod host;
mod protocol;

pub use error::PgHostError;
pub use host::{PgHost, ScopeSnapshot};
pub use protocol::{GroupDelta, PeerMessage, PeerVersion, decode_peer_message};

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
//
// `NodeSubstrate` is re-exported as an *authoring* surface -- a
// bring-your-own-runtime caller writes `impl NodeSubstrate for MyNode`
// against this root -- so the vocabulary of the trait's own methods
// comes with it: `GenCallEnvelope`, `LinkTarget`, `SendTarget`,
// `SpawnOptions`, `SpawnResponse`, `TimerError` and `MonitorTarget`.
pub use erly_etf::Term;
pub use erly_node_substrate::{
    GenCallEnvelope, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions, SpawnResponse,
    SubstrateEvent, TimerError,
};
pub use erly_symbols::{Atom, MonitorTarget, NodeName, Pid, Ref};
