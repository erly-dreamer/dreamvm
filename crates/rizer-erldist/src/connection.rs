//! Post-handshake connection state machine.
//!
//! [`Connection`] parses the 4-byte-prefixed distribution message stream
//! once the handshake is complete. Construct via
//! [`crate::Handshake::into_connection`].

use crate::{DFlags, DistError, DistMessage};

/// Events emitted by [`Connection::feed_bytes`].
#[derive(Debug)]
pub enum DistEvent {
    /// A successfully-parsed distribution control message.
    Message(DistMessage),

    /// A keepalive tick frame (4 bytes of zero).
    ///
    /// The adapter resets its inbound-tick deadline; the state machine
    /// itself owns no clock. Reference: `dist_util.erl` tick convention.
    Tick,

    /// A control-tuple opcode that is outside the v0.1 supported set.
    ///
    /// `raw` carries the full frame bytes for forensics. The connection
    /// remains open; the consumer may log and ignore.
    UnsupportedOp {
        /// The opcode byte that was not handled.
        op: u8,
        /// The full frame bytes for forensic logging.
        raw: Vec<u8>,
    },

    /// A frame that could not be decoded.
    ///
    /// The state machine transitions to a failed state; the adapter must
    /// close the socket.
    BadFrame {
        /// The typed decode error.
        source: DistError,
    },

    /// The peer closed the TCP connection (EOF on the read side).
    PeerClosed,
}

/// The post-handshake distribution connection state machine.
///
/// Construct via [`crate::Handshake::into_connection`] after the
/// handshake completes. Feed incoming bytes with
/// [`Connection::feed_bytes`]; encode outbound messages with
/// [`Connection::send`]; emit keepalive ticks with
/// [`Connection::send_tick`].
///
/// The 4-byte big-endian length prefix for post-handshake frames (per
/// `erl_dist_protocol.md` message-protocol section) is consumed inside
/// `feed_bytes`.
#[derive(Debug)]
#[allow(dead_code)] // fields wired up in item 8 (handshake body)
pub struct Connection {
    /// Partial-frame accumulator. Reused across `feed_bytes` calls to
    /// avoid per-call allocation.
    buffer: Vec<u8>,
    /// The capability flags negotiated during the handshake.
    negotiated_flags: DFlags,
    /// The local node's creation value (for encoding outbound identities).
    local_creation: u32,
    /// The peer node's creation value (for validating inbound identities).
    peer_creation: u32,
}

impl Connection {
    /// Construct a `Connection` from the negotiated handshake state.
    ///
    /// Called exclusively by [`crate::Handshake::into_connection`]; not part
    /// of the public API.
    pub(crate) fn from_handshake(
        negotiated_flags: DFlags,
        local_creation: u32,
        peer_creation: u32,
    ) -> Self {
        Self {
            buffer: Vec::new(),
            negotiated_flags,
            local_creation,
            peer_creation,
        }
    }

    /// Feed bytes from the socket into the post-handshake state machine.
    ///
    /// Parses one or more 4-byte-prefixed distribution frames per call
    /// per `erl_dist_protocol.md`. Emits a [`DistEvent::Message`] per
    /// parsed control message, [`DistEvent::Tick`] for keepalive frames,
    /// [`DistEvent::UnsupportedOp`] for known-but-out-of-scope opcodes,
    /// [`DistEvent::BadFrame`] for decode errors (fatal), and
    /// [`DistEvent::PeerClosed`] on EOF.
    pub fn feed_bytes(&mut self, bytes: &[u8]) -> Vec<DistEvent> {
        let _ = bytes;
        todo!()
    }

    /// Encode a typed control message into a length-prefixed frame.
    ///
    /// The returned bytes include the 4-byte big-endian length, the
    /// "no atom cache" distribution header (`'D'` followed by `0x00`
    /// per the out-of-scope decision in `docs/crates/rizer-erldist.md`),
    /// the encoded control tuple, and (where applicable) the encoded
    /// message payload.
    ///
    /// Returns `Err(DistError)` if the message cannot be encoded given
    /// the negotiated flags (e.g. attempting to send `Send` when
    /// `DFLAG_SEND_SENDER` is negotiated would be a programmer error;
    /// v0.1 bodies will sort this out).
    pub fn send(&mut self, msg: DistMessage) -> Result<Vec<u8>, DistError> {
        let _ = msg;
        todo!()
    }

    /// Emit a keepalive tick frame.
    ///
    /// Returns 4 bytes of zero (the tick convention from
    /// `dist_util.erl`). The adapter's timer wheel calls this on its
    /// tick interval; the state machine itself owns no clock.
    pub fn send_tick(&mut self) -> Vec<u8> {
        todo!()
    }
}
