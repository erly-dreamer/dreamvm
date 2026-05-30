//! Thin tokio-runtime bridge for `erly-pg-host-core`.
//!
//! `erly-pg-host-tokio` wires [`PgHost<AsyncMailbox>`] into the
//! `erly-node-tokio` drive loop. It re-exports the core types you need to
//! operate the host and provides a concrete [`PgHost`] type alias (hiding the
//! mailbox type parameter) plus async helper functions.
//!
//! ## Mailbox-vs-NodeEvent asymmetry
//!
//! The tokio node splits inbound events across two independent streams:
//!
//! - **Mailbox** (`host.mailbox().recv().await`) -- protocol messages
//!   delivered as `MailboxEvent::Message`, plus local monitor-down events as
//!   `MailboxEvent::MonitorDown`. Feed into [`handle_mailbox_event`].
//! - **NodeEvent** (`node.take_pending_events().await`) -- peer lifecycle:
//!   `NodeEvent::PeerConnected` and `NodeEvent::PeerDisconnected`. Feed into
//!   [`handle_node_event`].
//!
//! `erly-node-tokio`'s [`MailboxEvent`] has no peer-lifecycle variants, so a
//! second `handle_node_event` helper routes those separately. (Both nodes
//! actually deliver peer lifecycle on a node-level event stream; the blocking
//! node's `MailboxEvent::NodeUp` / `NodeDown` variants exist but are never
//! emitted -- see the blocking bridge.)
//!
//! ## Drive-loop sketch
//!
//! **Do not block solely on the mailbox.** `node.take_pending_events()` is a
//! non-blocking drain -- there is no awaitable "node event ready" signal -- so
//! a loop that `await`s `host.mailbox().recv()` between drains will not process
//! a `PeerDisconnected` (or any `NodeEvent`) until the *next* mailbox message.
//! On a quiet scope (stable membership exchanges no protocol traffic) that
//! starves peer-disconnect cleanup indefinitely. Bound the mailbox wait with a
//! tick so node events are drained promptly:
//!
//! ```ignore
//! use std::time::Duration;
//! use erly_pg_host_tokio::{PgHost, PgHostError, handle_mailbox_event,
//!                          handle_node_event, enable_peer_broadcast};
//! use erly_node_tokio::{Node, NodeConfig};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let node = Node::new(config)?;
//! let mut host = {
//!     let mut sub = node.substrate().await;
//!     PgHost::with_substrate(&mut sub, scope_name)?
//! }; // guard dropped; host persists as PgHost<AsyncMailbox>
//!
//! enable_peer_broadcast(&mut host, &node).await?;
//!
//! let tick = Duration::from_millis(100); // bounds peer-disconnect latency
//! loop {
//!     // Drain peer lifecycle from the NodeEvent stream every iteration.
//!     for ev in node.take_pending_events().await {
//!         handle_node_event(&mut host, &node, ev).await?;
//!     }
//!     // Wait for a mailbox message, but never longer than `tick`, so the
//!     // NodeEvent drain above runs even when no protocol traffic arrives.
//!     match tokio::time::timeout(tick, host.mailbox().recv()).await {
//!         Ok(Ok(event)) => handle_mailbox_event(&mut host, &node, event).await?,
//!         Ok(Err(_closed)) => break, // mailbox closed: host torn down
//!         Err(_elapsed) => {}        // tick: loop back to drain node events
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! The `tick` bound is a workaround for a node-tier gap: `erly-node-tokio` has
//! no awaitable node-event primitive to `select!` on. See the backlog item for
//! the planned `Notify`/channel signal that would let consumers wake on a node
//! event without polling.
//!
//! See `docs/crates/erly-pg-host-tokio.md` for full scope.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! (ADR 0009): depends on `erly-pg-host-core` (8), `erly-node-tokio` (7),
//! and `erly-node-substrate` (6).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use erly_pg_host_core::{
    GroupDelta, PeerMessage, PeerVersion, PgHostError, decode_peer_message,
};

/// A `pg` scope host bound to the tokio `Node`'s async mailbox type.
///
/// This is a concrete type alias over
/// `erly_pg_host_core::PgHost<erly_node_tokio::AsyncMailbox>`. Consumers
/// use this alias rather than the generic form; the mailbox type parameter is
/// hidden at the bridge tier.
pub type PgHost = erly_pg_host_core::PgHost<erly_node_tokio::AsyncMailbox>;

use erly_etf::Term;
use erly_node_substrate::SubstrateEvent;
use erly_node_tokio::{MailboxEvent, Node, NodeError, NodeEvent};
use erly_symbols::Atom;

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
/// - `MailboxEvent::Exit` / `MailboxEvent::Killed` are silently ignored --
///   the pg host does not use exit signals.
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
/// Collects the node's current peer list (the substrate seam has no `peers()`
/// method; distribution-layer state lives at the `Node` tier) and calls
/// [`PgHost::enable_peer_broadcast`] with it. Future peers auto-discover via
/// `NodeEvent::PeerConnected` -> [`handle_node_event`] -> `NodeUp`.
///
/// Call once after constructing the host with `PgHost::with_substrate`. A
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

/// Lower a typed [`erly_node_tokio::NodeDownReason`] to its OTP
/// `nodedown_reason` atom term.
///
/// Mirrors `erly-node-blocking/src/substrate_event.rs::node_down_reason_term`.
/// The atom names are OTP's `nodedown_reason` values (ADR 0026):
///
/// - [`NodeDownReason::Closed`] -> `connection_closed`
/// - [`NodeDownReason::TickTimeout`] | [`NodeDownReason::PeerNotResponding`]
///   -> `net_tick_timeout`
/// - [`NodeDownReason::Error`] -> `send_net_tick_failed`
///
/// The pg core ignores the reason payload entirely (it only needs the peer
/// node name from `NodeDown`), but the term is lowered faithfully so any
/// consumer that forwards the raw `SubstrateEvent` gets the OTP-correct atom.
fn node_down_reason_term(reason: &erly_node_tokio::NodeDownReason) -> Term {
    use erly_node_tokio::NodeDownReason;
    let name = match reason {
        NodeDownReason::Closed => "connection_closed",
        NodeDownReason::TickTimeout | NodeDownReason::PeerNotResponding => "net_tick_timeout",
        NodeDownReason::Error(_) => "send_net_tick_failed",
    };
    Term::Atom(Atom::from_utf8(name.as_bytes()).expect("static nodedown_reason atom"))
}
