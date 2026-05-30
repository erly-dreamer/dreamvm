//! Blocking-runtime bridge for `erly-pg-host-core`.
//!
//! `erly-pg-host-blocking` is a thin convenience layer that wires
//! [`erly_pg_host_core::PgHost`] into the `erly-node-blocking` drive loop.
//! It re-exports the core types you need to operate the host and provides a
//! concrete [`PgHost`] type alias (hiding the mailbox type parameter) plus a
//! [`handle_mailbox_event`] helper that converts a blocking [`MailboxEvent`]
//! into a [`SubstrateEvent`] and dispatches it to the host.
//!
//! ## Drive-loop sketch
//!
//! ```ignore
//! use std::time::Duration;
//! use erly_pg_host_blocking::{PgHost, PgHostError, handle_mailbox_event, enable_peer_broadcast};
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
//!     node.poll(Duration::from_millis(100));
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

use erly_node_blocking::{MailboxEvent, Node, NodeError};
use erly_node_substrate::SubstrateEvent;

/// Feed one drained [`MailboxEvent`] into the host on a blocking [`Node`].
///
/// The blocking node already structures peer lifecycle (`NodeUp` /
/// `NodeDown`) and monitor-downs onto the mailbox, so this single lift
/// covers join/leave-driven monitor downs AND peer discover/disconnect. It
/// converts the concrete [`MailboxEvent`] into a [`SubstrateEvent`] (via
/// the existing `From<MailboxEvent>` impl in `erly-node-blocking`) and
/// dispatches it to [`PgHost::handle_event`].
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
/// no `peers()` method -- that is distribution-layer state). Future peers
/// auto-discover via the `NodeUp` events the mailbox delivers.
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
