//! Outbound-capture seam for a Mode-A [`Node`] with no peer transport.
//!
//! [`Node`]: crate::Node
//!
//! # Why this exists
//!
//! A Mode-A node binds no listener and registers no peer connections: every
//! `Node::send` to a `SendTarget::RemotePid` / `RemoteName` reaches
//! `NodeCore::send_to_peer_tx`, finds no peer sender, and is dropped (the
//! peer-not-connected path is correct for Mode A: there is nothing to send
//! over).
//!
//! Some consumers run their *own* distribution transport underneath a Mode-A
//! node and want those self-initiated outbound protocol sends instead of
//! dropping them. The canonical case is a `erly-pg-host-tokio` `PgHost` hosted
//! on a Mode-A node by an external runtime (DREAM): the host's `discover` /
//! `local_data` / `update` sends must ride the external transport, not the
//! (absent) Mode-A peer transport.
//!
//! When outbound capture is enabled (via [`crate::Node::enable_outbound_capture`])
//! a remote send that would otherwise be dropped is instead queued as a
//! [`CapturedSend`]. The consumer drains the queue with
//! [`crate::Node::drain_captured_outbound`] and re-emits each entry over its own
//! transport.
//!
//! Capture is opt-in and only intercepts sends with no live peer sender, so it
//! never changes Mode-B / Mode-C behaviour: once a real peer connection is
//! registered, sends route to it as before.

use erly_etf::Term;
use erly_symbols::{Atom, Pid};

/// A self-initiated outbound send captured from a Mode-A node because no peer
/// transport carried it.
///
/// `peer` is the destination node name the send was addressed to (the
/// `SendTarget::RemotePid` pid's node, or the `SendTarget::RemoteName` node).
/// `message` carries the payload and addressing as encoded on the wire, so the
/// consumer can re-emit it over its own transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedSend {
    /// The destination node name the original `Node::send` targeted.
    pub peer: erly_symbols::NodeName,
    /// The captured message: a directed pid send or a registered-name send.
    pub message: CapturedMessage,
}

/// The captured payload, mirroring the two outbound `DistMessage` shapes a
/// Mode-A consumer produces: a `DOP_SEND` to a remote pid and a `DOP_REG_SEND`
/// to a registered name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapturedMessage {
    /// A `Node::send(SendTarget::RemotePid(to), payload)`: a directed send to
    /// a remote pid (`DOP_SEND` on the wire).
    ToPid {
        /// The destination pid.
        to: Pid,
        /// The message payload (an already-encoded ETF term).
        payload: Term,
    },
    /// A `Node::send(SendTarget::RemoteName { name, .. }, payload)`: a send to
    /// a registered name (`DOP_REG_SEND` on the wire).
    ToName {
        /// The sender pid recorded in the `DOP_REG_SEND` envelope.
        from: Pid,
        /// The destination registered name.
        to_name: Atom,
        /// The message payload (an already-encoded ETF term).
        payload: Term,
    },
}

impl CapturedSend {
    /// The payload term, regardless of addressing shape.
    pub fn payload(&self) -> &Term {
        match &self.message {
            CapturedMessage::ToPid { payload, .. } => payload,
            CapturedMessage::ToName { payload, .. } => payload,
        }
    }
}
