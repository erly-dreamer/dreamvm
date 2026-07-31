//! Blocking-runtime drive loop for the substrate-generic `pg` scope host.
//!
//! Wires [`erly_pg_host_core::PgHost`] onto [`erly_node_blocking::Node`] so a
//! Rust-side BEAM node can own a `pg` scope: tracking local membership,
//! broadcasting join/leave deltas to peer scopes, and serving subscriptions.
//! The membership state machine, peer-broadcast protocol, and subscription
//! logic live in the core crate; this bridge adds a concrete [`PgHost`] type
//! alias (hiding the mailbox type parameter) and the driver helpers that feed
//! the two event channels a blocking `pg` host consumes.
//!
//! Bring-your-own-substrate callers link [`erly_pg_host_core`] directly.
//!
//! ## Quick start
//!
//! Construct the host over a blocking [`Node`], optionally register it in the
//! cross-node overlay, then drain both event channels from your poll loop:
//! peer connect/disconnect from [`Node::poll`], and the host's mailbox for
//! protocol terms and member monitor downs.
//!
//! ```ignore
//! use std::time::Duration;
//! use erly_pg_host_blocking::{
//!     PgHost, enable_peer_broadcast, handle_mailbox_event, handle_node_event,
//! };
//! use erly_node_blocking::{Node, NodeConfig};
//! use erly_symbols::Atom;
//!
//! let mut node = Node::start_no_epmd(NodeConfig::default())?;
//! let mut host = PgHost::with_substrate(&mut node, Atom::known("my_scope"))?;
//!
//! // Register in the cross-node overlay using the node's current peers.
//! enable_peer_broadcast(&mut host, &mut node)?;
//!
//! loop {
//!     // Peer lifecycle arrives on Node::poll's event stream.
//!     for ev in node.poll(Duration::from_millis(100)) {
//!         handle_node_event(&mut host, &mut node, ev)?;
//!     }
//!     // Protocol terms and member monitor downs arrive on the mailbox.
//!     while let Ok(Some(ev)) = host.mailbox().try_recv() {
//!         handle_mailbox_event(&mut host, &mut node, ev)?;
//!     }
//! }
//! ```
//!
//! ## Background
//!
//! [`erly_pg_host_core`] implements the `pg` scope state machine and explains
//! the distributed process-groups concept this host serves. This bridge
//! exists because the drive loop that pumps events into the host has a
//! runtime shape: blocking here, asynchronous under tokio. Such
//! runtime-specific glue cannot live in the runtime-neutral core, so the
//! bridge re-exports the core's public types and supplies the adapter
//! functions that turn blocking events into the substrate-neutral events the
//! core consumes.
//!
//! A `pg` host reads from two channels. Peer connect/disconnect is a
//! node-level event the blocking node surfaces in the [`NodeEvent`] stream
//! returned by [`Node::poll`]; protocol terms and member monitor downs are
//! per-process inbound delivered to the host's mailbox. The bridge gives
//! each channel its own driver helper so the caller drives both from one
//! poll loop.
//!
//! ## Main types
//!
//! - [`PgHost`] - the host handle bound to the blocking `Node`'s mailbox
//!   type. Construct via [`PgHost::with_substrate`].
//! - [`handle_mailbox_event`] - feeds one drained [`MailboxEvent`] (a
//!   protocol term or a member monitor down) into the host.
//! - [`handle_node_event`] - feeds one [`NodeEvent`] (a peer connect or
//!   disconnect) into the host, routing peer lifecycle into the overlay.
//! - [`enable_peer_broadcast`] - registers the host in the cross-node overlay
//!   using the node's current peer set.
//! - [`PgHostError`], [`GroupDelta`], [`PeerMessage`], [`PeerVersion`],
//!   [`decode_peer_message`] - re-exported from [`erly_pg_host_core`].
//!
//! ## Related crates
//!
//! - `erly-pg-host-core` - the substrate-generic `pg` scope host this bridge
//!   drives.
//! - `erly-pg-host-tokio` - asynchronous sibling over `erly-node-tokio`.
//! - `erly-pg` - client-side codec for querying a remote node's `pg` module.
//! - `erly-node-blocking` - the concrete substrate used here.
//!
//! ## Runtime stance
//!
//! Blocking. Depends on `erly-node-blocking` for the concrete substrate and
//! `erly-pg-host-core` for the host logic. The crate is
//! `forbid(unsafe_code)`. For an asynchronous drive loop, use the `-tokio`
//! sibling.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use erly_pg_host_core::{
    GroupDelta, PeerMessage, PeerVersion, PgHostError, decode_peer_message,
};

/// A `pg` scope host bound to the blocking `Node`'s mailbox type.
///
/// This is a concrete type alias over
/// `erly_pg_host_core::PgHost<erly_node_blocking::Mailbox>`. Callers
/// use this alias rather than the generic form; the mailbox type parameter
/// is hidden at the bridge tier.
pub type PgHost = erly_pg_host_core::PgHost<erly_node_blocking::Mailbox>;

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
pub use erly_node_blocking::{Mailbox, MailboxEvent, Node, NodeError, NodeEvent};

use erly_node_blocking::node_down_reason_term;
use erly_node_substrate::SubstrateEvent;

/// Feed one drained [`MailboxEvent`] into the host on a blocking [`Node`].
///
/// The mailbox carries the host's per-process inbound: inbound pg protocol
/// terms (`MailboxEvent::Message`, the `discover` / `local_data` / `update`
/// exchange) and member-departure monitor downs (`MailboxEvent::MonitorDown`).
/// This lifts the concrete [`MailboxEvent`] to a [`SubstrateEvent`] (via the
/// `From<MailboxEvent>` impl in `erly-node-blocking`) and dispatches it to
/// [`PgHost::handle_event`].
///
/// Peer connect/disconnect does not arrive on the mailbox. The blocking node
/// surfaces peer lifecycle in the [`NodeEvent`] stream returned by
/// [`Node::poll`]; drive those events through [`handle_node_event`].
///
/// # Errors
///
/// Returns [`PgHostError::Substrate`] if a substrate `send`, `register`,
/// or `monitor` call fails while processing the event.
pub fn handle_mailbox_event(
    host: &mut PgHost,
    node: &mut Node,
    event: MailboxEvent,
) -> Result<(), PgHostError<NodeError>> {
    host.handle_event(node, SubstrateEvent::from(event))
}

/// Feed one [`NodeEvent`] (from [`Node::poll`]) into the host, routing peer
/// lifecycle into the cross-node overlay.
///
/// The blocking node delivers peer connect/disconnect as
/// [`NodeEvent::PeerConnected`] / [`NodeEvent::PeerDisconnected`] in the
/// `Vec<NodeEvent>` returned by [`Node::poll`], the same node-level event
/// stream the tokio node exposes via `take_pending_events`, not the mailbox.
/// This maps them onto the substrate-neutral peer lifecycle the core drives:
///
/// - [`NodeEvent::PeerConnected`] -> [`SubstrateEvent::NodeUp`]: the core
///   sends `discover` to the newly connected peer (when broadcast is enabled).
/// - [`NodeEvent::PeerDisconnected`] -> [`SubstrateEvent::NodeDown`]: the core
///   drops the peer and removes its contributed members, with the typed
///   [`erly_node_blocking::NodeDownCause`] lowered to its OTP `nodedown_reason` atom term.
/// - All other [`NodeEvent`] variants are ignored by the pg host.
///
/// Drive this from the poll loop alongside the mailbox drain:
///
/// ```ignore
/// for ev in node.poll(timeout) {
///     handle_node_event(&mut host, &mut node, ev)?;
/// }
/// while let Ok(Some(ev)) = host.mailbox().try_recv() {
///     handle_mailbox_event(&mut host, &mut node, ev)?;
/// }
/// ```
///
/// # Errors
///
/// Returns [`PgHostError::Substrate`] if a substrate `send` or `demonitor`
/// call fails while processing the event.
pub fn handle_node_event(
    host: &mut PgHost,
    node: &mut Node,
    event: NodeEvent,
) -> Result<(), PgHostError<NodeError>> {
    let substrate_event = match event {
        NodeEvent::PeerConnected { node: peer, .. } => SubstrateEvent::NodeUp(peer),
        NodeEvent::PeerDisconnected { node: peer, reason } => SubstrateEvent::NodeDown {
            node: peer,
            reason: node_down_reason_term(&reason),
        },
        _ => return Ok(()),
    };
    host.handle_event(node, substrate_event)
}

/// Register the host in the cross-node overlay using the node's current
/// peer set.
///
/// Convenience wrapper: collects `node.peers()` first (an immutable borrow)
/// then calls [`PgHost::enable_peer_broadcast`] with `node` (a mutable
/// borrow) and the collected peer list. The collection step is necessary
/// to avoid holding the immutable borrow while passing a mutable reference
/// to the same `Node` value.
///
/// The core needs the initial peer set explicitly; the substrate seam has
/// no `peers()` method, since that is distribution-layer state. Peers that
/// connect *later* auto-discover via [`handle_node_event`] (the
/// [`NodeEvent::PeerConnected`] from [`Node::poll`] -> `NodeUp`).
///
/// # Errors
///
/// Returns [`PgHostError::Substrate`] if name registration or any outbound
/// `discover` send fails.
pub fn enable_peer_broadcast(
    host: &mut PgHost,
    node: &mut Node,
) -> Result<(), PgHostError<NodeError>> {
    let peers = node.peers();
    host.enable_peer_broadcast(node, &peers)
}
