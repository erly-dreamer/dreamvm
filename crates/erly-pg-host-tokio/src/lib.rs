//! Operate a server-side `pg` (process groups) scope host inside a
//! tokio-driven Rust BEAM node.
//!
//! This crate wires [`PgHost`] from `erly-pg-host-core` into the
//! [`erly_node_tokio::Node`] drive loop. It re-exports the core host types,
//! exposes a concrete [`PgHost`] alias pinned to the tokio async mailbox, and
//! provides async helpers that turn drained mailbox and node events into the
//! substrate events the host understands.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_pg_host_tokio::{
//!     PgHost, enable_peer_broadcast, handle_mailbox_event, handle_node_event,
//! };
//! use erly_node_tokio::{Node, NodeConfig};
//! use erly_symbols::Atom;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let node = Node::new(NodeConfig::default())?;
//!
//! let mut host = {
//!     let mut sub = node.substrate().await;
//!     PgHost::with_substrate(&mut sub, Atom::known("my_scope"))?
//! };
//!
//! enable_peer_broadcast(&mut host, &node).await?;
//!
//! loop {
//!     // Arm the node-event signal before draining so a push between arm and
//!     // drain wakes the next iteration.
//!     let notified = node.pending_events_notified();
//!
//!     for ev in node.take_pending_events().await {
//!         handle_node_event(&mut host, &node, ev).await?;
//!     }
//!
//!     // Wake on either a mailbox message or a new node event, with no
//!     // polling tick.
//!     tokio::select! {
//!         result = host.mailbox().recv() => match result {
//!             Ok(event) => handle_mailbox_event(&mut host, &node, event).await?,
//!             Err(_closed) => break,
//!         },
//!         _ = notified => {}
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! OTP's `pg` module implements distributed named process groups: a process
//! joins a group under a scope, and any process on any node in the scope can
//! ask for the group's members. Each scope runs a `data_publisher` gen_server
//! per node; those servers discover each other on nodeup, exchange a full
//! local snapshot once, then broadcast incremental join/leave deltas.
//! `erly-pg-host-core` implements that server side, generic over a
//! [`erly_node_substrate::NodeSubstrate`]. This crate supplies the tokio
//! binding: a concrete `PgHost<AsyncMailbox>` alias and the helpers the drive
//! loop calls.
//!
//! ## Main entry points
//!
//! - [`PgHost`] - the scope host handle, pinned to the tokio async mailbox.
//!   Construct via [`PgHost::with_substrate`] inside a substrate guard.
//! - [`handle_mailbox_event`] - feed one drained mailbox event (inbound
//!   protocol terms and local member monitor-downs) into the host.
//! - [`handle_node_event`] - feed one peer-lifecycle node event
//!   (`PeerConnected` / `PeerDisconnected`) into the cross-node overlay.
//! - [`enable_peer_broadcast`] - register the host and probe existing peers to
//!   join the overlay. Call once after construction.
//!
//! ## Related crates
//!
//! - `erly-pg-host-core` - the substrate-generic host this crate drives.
//! - `erly-pg-host-blocking` - the blocking sibling, for `!Send`
//!   single-threaded drivers.
//! - `erly-node-tokio` - the tokio node whose mailbox, substrate, and event
//!   stream this bridge binds to.
//! - `erly-pg` - the client-side codec for querying a *remote* BEAM node's
//!   `pg` module.
//!
//! ## Runtime stance
//!
//! Tokio. Each helper acquires the node's substrate guard per call and
//! releases it across each `.await`. The public async surface is
//! cancellation-safe: dropping a future leaves the host state consistent.
//!
//! This is a thin bridge. Membership tracking, peer-broadcast protocol, and
//! OTP 29 / legacy version negotiation all live in `erly-pg-host-core`; see
//! that crate for the full request surface.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use erly_node_tokio::NodeError;
pub use erly_pg_host_core::{
    GroupDelta, PeerMessage, PeerVersion, PgHostError, decode_peer_message,
};

/// A `pg` scope host bound to the tokio `Node`'s async mailbox type.
///
/// Concrete alias for `erly_pg_host_core::PgHost<erly_node_tokio::AsyncMailbox>`.
/// Use this rather than the generic form; the mailbox type parameter is an
/// internal detail of the substrate layer.
pub type PgHost = erly_pg_host_core::PgHost<erly_node_tokio::AsyncMailbox>;

use erly_node_substrate::SubstrateEvent;
use erly_node_tokio::node_down_reason_term;

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
pub use erly_node_tokio::{AsyncMailbox, MailboxEvent, Node, NodeEvent};

/// Feed one [`MailboxEvent`] from the host's async mailbox into the host.
///
/// Maps to the corresponding [`SubstrateEvent`] and calls
/// `host.handle_event`. Recognised mappings:
///
/// - `MailboxEvent::Message(t)` -> `SubstrateEvent::Message(t)`: inbound
///   pg protocol terms (`discover`, `local_data`, `update` and legacy v0
///   forms) arrive as plain `REG_SEND` messages.
/// - `MailboxEvent::MonitorDown { ref_, target, reason }` ->
///   `SubstrateEvent::MonitorDown { .. }`: local member pids monitored by
///   the host fire here on exit; the host auto-removes them from all groups.
/// - `MailboxEvent::Exit`, `MailboxEvent::Killed`, `MailboxEvent::GenCall`,
///   and `MailboxEvent::SysCall` are silently ignored: the pg host does not
///   use exit signals, gen_call, or the sys protocol.
///
/// # Errors
///
/// Returns [`PgHostError::Substrate`] if a substrate `send`, `register`, or
/// `monitor` call fails while processing the event.
pub async fn handle_mailbox_event(
    host: &mut PgHost,
    node: &Node,
    event: MailboxEvent,
) -> Result<(), PgHostError<NodeError>> {
    let ev = match event {
        MailboxEvent::Message(t) => SubstrateEvent::Message(t),
        MailboxEvent::MonitorDown {
            ref_,
            target,
            reason,
        } => SubstrateEvent::MonitorDown {
            ref_,
            target,
            reason,
        },
        // Exit / Killed / GenCall / SysCall are not part of the pg host contract.
        MailboxEvent::Exit { .. }
        | MailboxEvent::Killed { .. }
        | MailboxEvent::GenCall { .. }
        | MailboxEvent::SysCall { .. } => return Ok(()),
    };
    let mut sub = node.substrate().await;
    host.handle_event(&mut sub, ev)
}

/// Feed one [`NodeEvent`] from the node's event stream into the host.
///
/// The tokio node delivers peer lifecycle on its separate `NodeEvent` stream
/// (not in the mailbox). This helper maps the two peer-lifecycle variants to
/// [`SubstrateEvent::NodeUp`] / [`SubstrateEvent::NodeDown`] and forwards
/// them to the host's state machine. All other `NodeEvent` variants are
/// silently ignored.
///
/// - `NodeEvent::PeerConnected { node: peer, .. }` -> `SubstrateEvent::NodeUp(peer)`:
///   if peer broadcast is enabled the host sends `discover` to the new node.
/// - `NodeEvent::PeerDisconnected { node: peer, reason }` ->
///   `SubstrateEvent::NodeDown { node: peer, reason: <otp_atom_term> }`:
///   the host drops that peer and removes its contribution from the overlay.
///
/// # Errors
///
/// Returns [`PgHostError::Substrate`] if a substrate `send` call fails while
/// processing the event.
pub async fn handle_node_event(
    host: &mut PgHost,
    node: &Node,
    event: NodeEvent,
) -> Result<(), PgHostError<NodeError>> {
    let ev = match event {
        NodeEvent::PeerConnected {
            node: peer,
            direction: _,
        } => SubstrateEvent::NodeUp(peer),
        NodeEvent::PeerDisconnected { node: peer, reason } => SubstrateEvent::NodeDown {
            node: peer,
            reason: node_down_reason_term(&reason),
        },
        // SpawnRequest, InboundHandshakeFailed, and future variants ignored.
        _ => return Ok(()),
    };
    let mut sub = node.substrate().await;
    host.handle_event(&mut sub, ev)
}

/// Register the host under the scope atom and probe all currently-connected
/// peers, joining the cross-node overlay.
///
/// Collects the node's current peer list and calls
/// [`PgHost::enable_peer_broadcast`] with it. Peers that connect later
/// auto-discover via `NodeEvent::PeerConnected` routed through
/// [`handle_node_event`].
///
/// Call once after constructing the host with [`PgHost::with_substrate`]. A
/// host that never calls this stays a single-node participant.
///
/// # Errors
///
/// Returns [`PgHostError::Substrate`] if name registration or any outbound
/// `discover` send fails.
pub async fn enable_peer_broadcast(
    host: &mut PgHost,
    node: &Node,
) -> Result<(), PgHostError<NodeError>> {
    let peers = node.peers().await;
    let mut sub = node.substrate().await;
    host.enable_peer_broadcast(&mut sub, &peers)
}
