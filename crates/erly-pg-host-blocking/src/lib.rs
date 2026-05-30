//! Blocking-runtime bridge for `erly-pg-host-core`.
//!
//! `erly-pg-host-blocking` is a thin convenience layer that wires
//! [`erly_pg_host_core::PgHost`] into the `erly-node-blocking` drive loop.
//! It re-exports the core types you need to operate the host and provides a
//! concrete [`PgHost`] type alias (hiding the mailbox type parameter) plus
//! two driver helpers: [`handle_mailbox_event`] (the host's per-process
//! inbound -- protocol terms + member monitor downs) and [`handle_node_event`]
//! (peer connect/disconnect, which the blocking node delivers in the
//! `Vec<NodeEvent>` from [`Node::poll`], NOT the mailbox).
//!
//! ## Drive-loop sketch
//!
//! ```ignore
//! use std::time::Duration;
//! use erly_pg_host_blocking::{
//!     PgHost, PgHostError, handle_mailbox_event, handle_node_event, enable_peer_broadcast,
//! };
//! use erly_node_blocking::{Node, NodeConfig};
//! use erly_symbols::Atom;
//!
//! fn scope_atom() -> Atom { Atom::from_utf8(b"my_scope").unwrap() }
//!
//! let mut node = Node::start_no_epmd(config)?;
//! let mut host = PgHost::with_substrate(&mut node, scope_atom())?;
//!
//! // Optionally join the cross-node overlay.
//! enable_peer_broadcast(&mut host, &mut node)?;
//!
//! loop {
//!     // Peer connect/disconnect comes from poll()'s NodeEvent stream.
//!     for ev in node.poll(Duration::from_millis(100)) {
//!         handle_node_event(&mut host, &mut node, ev)?;
//!     }
//!     // Protocol terms + member monitor downs come from the host's mailbox.
//!     while let Ok(Some(ev)) = host.mailbox().try_recv() {
//!         handle_mailbox_event(&mut host, &mut node, ev)?;
//!     }
//! }
//! ```
//!
//! See `docs/crates/erly-pg-host-blocking.md` for full scope.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! (ADR 0009): depends on `erly-pg-host-core` (8) and
//! `erly-node-blocking` (7).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use erly_pg_host_core::{
    GroupDelta, PeerMessage, PeerVersion, PgHostError, decode_peer_message,
};

/// A `pg` scope host bound to the blocking `Node`'s mailbox type.
///
/// This is a concrete type alias over
/// `erly_pg_host_core::PgHost<erly_node_blocking::Mailbox>`. Consumers
/// use this alias rather than the generic form; the mailbox type parameter
/// is hidden at the bridge tier.
pub type PgHost = erly_pg_host_core::PgHost<erly_node_blocking::Mailbox>;

use erly_etf::Term;
use erly_node_blocking::{MailboxEvent, Node, NodeDownReason, NodeError, NodeEvent};
use erly_node_substrate::SubstrateEvent;
use erly_symbols::Atom;

/// Feed one drained [`MailboxEvent`] into the host on a blocking [`Node`].
///
/// The mailbox carries the host's per-process inbound: inbound pg protocol
/// terms (`MailboxEvent::Message` -- the `discover` / `local_data` / `update`
/// exchange) and member-departure monitor downs (`MailboxEvent::MonitorDown`).
/// This lifts the concrete [`MailboxEvent`] to a [`SubstrateEvent`] (via the
/// `From<MailboxEvent>` impl in `erly-node-blocking`) and dispatches it to
/// [`PgHost::handle_event`].
///
/// **Peer lifecycle does NOT arrive here.** Peer connect/disconnect is a
/// node-level event the blocking node surfaces in the `Vec<NodeEvent>`
/// returned by [`Node::poll`], not in any mailbox -- drive those through
/// [`handle_node_event`]. (`MailboxEvent::NodeUp` / `NodeDown` exist in the
/// enum but the blocking node does not emit them.)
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
/// `Vec<NodeEvent>` returned by [`Node::poll`] -- the same node-level event
/// stream the tokio node exposes via `take_pending_events`, not the mailbox.
/// This maps them onto the substrate-neutral peer lifecycle the core drives:
///
/// - [`NodeEvent::PeerConnected`] -> [`SubstrateEvent::NodeUp`]: the core
///   sends `discover` to the newly connected peer (when broadcast is enabled).
/// - [`NodeEvent::PeerDisconnected`] -> [`SubstrateEvent::NodeDown`]: the core
///   drops the peer and removes its contributed members, with the typed
///   [`NodeDownReason`] lowered to its OTP `nodedown_reason` atom term.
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

/// Lower a typed [`NodeDownReason`] to its OTP `nodedown_reason` atom term,
/// mirroring the blocking node's own `From<MailboxEvent>` lowering: `Closed`
/// -> `connection_closed`, `TickTimeout` / `PeerNotResponding` ->
/// `net_tick_timeout`, `Error` -> `send_net_tick_failed`. The pg core ignores
/// the reason payload (it drops the peer regardless), but the term is lowered
/// faithfully so a consumer inspecting the event sees the OTP-shaped reason.
fn node_down_reason_term(reason: &NodeDownReason) -> Term {
    let name = match reason {
        NodeDownReason::Closed => "connection_closed",
        NodeDownReason::TickTimeout | NodeDownReason::PeerNotResponding => "net_tick_timeout",
        NodeDownReason::Error(_) => "send_net_tick_failed",
    };
    Term::Atom(Atom::from_utf8(name.as_bytes()).expect("static nodedown_reason atom"))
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
/// The core needs the initial peer set explicitly (the substrate seam has
/// no `peers()` method -- that is distribution-layer state). Peers that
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
