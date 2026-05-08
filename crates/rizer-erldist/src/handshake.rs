//! Handshake state machine.
//!
//! [`Handshake`] drives the multi-step distribution handshake exchange,
//! mirroring the `gen_statem` transitions in `lib/kernel/src/dist_util.erl`.
//!
//! Initiator path: `send_name` -> `recv_status` -> `recv_challenge` ->
//! `send_challenge_reply` -> `recv_challenge_ack` -> `Complete`.
//!
//! Acceptor path: `recv_name` -> `send_status` + `send_challenge` ->
//! `recv_challenge_reply` -> `send_challenge_ack` -> `Complete`.

use rizer_symbols::NodeName;

use crate::{
    AuthStage, CloseReason, Connection, DFlag, DFlags, DistError, HandshakeIdentity, HandshakeRole,
    PeerInfo,
};

/// Current state of the handshake exchange.
///
/// Mirrors the wire stages in `dist_util.erl`. The state transitions
/// progress in one direction; `Failed` is terminal.
#[derive(Debug)]
pub enum HandshakeState {
    // ---- Initiator path ----
    /// Sent `send_name`; awaiting the `recv_status` reply.
    AwaitingStatus,
    /// Status `ok` received; awaiting `recv_challenge` from the acceptor.
    AwaitingChallenge,
    /// Sent `send_challenge_reply`; awaiting `recv_challenge_ack`.
    AwaitingChallengeAck,

    // ---- Acceptor path ----
    /// Start state for the acceptor; awaiting the initiator's `send_name`.
    AwaitingName,
    /// Sent `send_status` + `send_challenge`; awaiting
    /// `recv_challenge_reply` from the initiator.
    AwaitingChallengeReply,

    // ---- Terminal states ----
    /// The handshake completed successfully.
    Complete,
    /// The handshake failed with a typed error.
    Failed(DistError),
}

/// Events emitted by [`Handshake::feed_bytes`].
///
/// The adapter processes each event in order. Multiple events may be
/// emitted per `feed_bytes` call (e.g. `WriteBytes` for a status reply
/// followed immediately by `WriteBytes` for `send_challenge`).
#[derive(Debug)]
pub enum HandshakeEvent {
    /// The adapter must write these bytes to the socket.
    WriteBytes(Vec<u8>),

    /// The handshake completed successfully.
    ///
    /// The adapter should call [`Handshake::into_connection`] to obtain
    /// the [`Connection`] driver.
    HandshakeComplete {
        /// Validated identity of the remote peer.
        peer: PeerInfo,
        /// The bitwise AND of local and peer flags after
        /// `expand_mandatory_25_flag` normalisation
        /// (`dist_util.erl`).
        negotiated_flags: DFlags,
    },

    /// The acceptor assigned this node a dynamic name (`DFLAG_NAME_ME`
    /// / `'named:'` status branch).
    ///
    /// v0.1 supports receiving this event (acceptor-side parsing) but
    /// does not initiate `DFLAG_NAME_ME` requests. See Open question 5
    /// in the scope doc.
    DynamicNameAssigned {
        /// The node name assigned by the acceptor.
        name: NodeName,
        /// The creation value assigned along with the name.
        creation: u32,
    },

    /// A cookie-digest mismatch occurred.
    ///
    /// The state machine transitions to [`HandshakeState::Failed`].
    /// The adapter must close the socket.
    AuthFailed {
        /// Which handshake stage produced the failure.
        stage: AuthStage,
    },

    /// The peer's `send_name` used the legacy `'n'` packet (dist
    /// version 5, OTP 22 or earlier).
    ///
    /// v0.1 targets dist version 6 (OTP 23+) and rejects legacy shapes.
    UnsupportedVersion {
        /// The version the peer reported, if it could be parsed.
        peer_supports: Option<u16>,
    },

    /// The peer did not set a flag that v0.1 requires.
    ///
    /// One event is emitted per missing flag. The state machine
    /// transitions to [`HandshakeState::Failed`].
    MissingMandatoryFlag {
        /// The flag that was absent.
        flag: DFlag,
    },

    /// The peer set a capability flag that v0.1 cannot honor.
    ///
    /// For example, `DFLAG_DIST_HDR_ATOM_CACHE` (atom cache is out of
    /// scope). The state machine transitions to [`HandshakeState::Failed`].
    BadCapabilities {
        /// Human-readable description of the rejected capability.
        reason: String,
    },

    /// The acceptor reported that a connection from this node is already
    /// active.
    ///
    /// v0.1 automatically emits `WriteBytes(b"sfalse\n")` to decline the
    /// takeover and transitions to [`HandshakeState::Failed`].
    StatusAlive {
        /// The peer node name the acceptor reported as already connected.
        peer: NodeName,
    },

    /// The peer closed the connection mid-handshake.
    Closed {
        /// The reason the connection closed.
        reason: CloseReason,
    },
}

/// The distribution handshake state machine.
///
/// Construct via [`Handshake::initiate`] (outbound connection) or
/// [`Handshake::accept`] (inbound connection), then feed bytes with
/// [`Handshake::feed_bytes`] until [`HandshakeEvent::HandshakeComplete`]
/// is emitted. Finally, call [`Handshake::into_connection`] to obtain
/// the [`Connection`] driver.
///
/// The 2-byte big-endian packet framing for the handshake stage (per
/// `erl_dist_protocol.md`) is consumed inside `feed_bytes`.
#[derive(Debug)]
#[allow(dead_code)] // fields wired up in item 8 (handshake body)
pub struct Handshake {
    /// Initiator or acceptor.
    role: HandshakeRole,
    /// Current state of the handshake exchange.
    state: HandshakeState,
    /// The local node's announced identity.
    local: HandshakeIdentity,
    /// Known for the initiator up-front; set by the acceptor after
    /// receiving `send_name`.
    peer_name: Option<NodeName>,
    /// Filled from the wire during `recv_challenge` (initiator) or
    /// `recv_name` (acceptor).
    peer_creation: Option<u32>,
    /// Filled from the wire during `recv_challenge` (initiator) or
    /// `recv_name` (acceptor).
    peer_flags: Option<DFlags>,
    /// The cookie used for digest computation, owned per-handshake.
    cookie: String,
    /// The challenge value this node generated (`gen_challenge()`).
    challenge_sent: Option<u32>,
    /// The challenge value received from the peer.
    challenge_recv: Option<u32>,
    /// Partial-frame accumulator. The handshake uses 16-bit packet
    /// headers; `feed_bytes` buffers incomplete frames here.
    buffer: Vec<u8>,
}

impl Handshake {
    /// Construct an outbound (initiator) handshake state machine.
    ///
    /// Returns the `Handshake` and the initial wire bytes to send (a
    /// `'N'` `send_name` packet per `erl_dist_protocol.md`).
    ///
    /// `peer_creation` is the creation value from EPMD's `PORT2_RESP`
    /// (needed for bookkeeping in OTP 23+ per the scope doc; not used
    /// in the wire bytes themselves).
    ///
    /// Reference: `dist_util.erl` `send_name` and `dist.h`
    /// `DFLAG_DIST_DEFAULT`.
    pub fn initiate(
        local: HandshakeIdentity,
        peer_name: NodeName,
        cookie: &str,
        peer_creation: u32,
        dflags: DFlags,
    ) -> (Handshake, Vec<u8>) {
        let _ = peer_creation;
        let _ = dflags;
        let _ = peer_name;
        let _ = cookie;
        let _ = local;
        todo!()
    }

    /// Construct an inbound (acceptor) handshake state machine.
    ///
    /// The returned `Handshake` is in [`HandshakeState::AwaitingName`];
    /// the adapter reads bytes from the socket and feeds them via
    /// [`Handshake::feed_bytes`].
    ///
    /// Reference: `dist_util.erl` accept-side sequence.
    pub fn accept(local: HandshakeIdentity, cookie: &str, dflags: DFlags) -> Handshake {
        let _ = cookie;
        let _ = dflags;
        let _ = local;
        todo!()
    }

    /// Feed bytes from the socket into the handshake state machine.
    ///
    /// Buffers partial frames internally (using the 2-byte big-endian
    /// handshake framing per `erl_dist_protocol.md`). Returns zero or
    /// more events per call; the adapter processes each in order.
    ///
    /// Bytes are consumed from `bytes` as complete handshake packets are
    /// parsed; any trailing bytes beyond the last complete packet are
    /// retained in the internal buffer.
    pub fn feed_bytes(&mut self, bytes: &[u8]) -> Vec<HandshakeEvent> {
        let _ = bytes;
        todo!()
    }

    /// Consume the handshake and return the post-handshake
    /// [`Connection`] driver.
    ///
    /// Returns `Ok(Connection)` if the state machine reached
    /// [`HandshakeState::Complete`]; returns `Err(Box<Handshake>)` if
    /// the handshake is not yet complete, boxing the returned value to
    /// keep the `Err`-variant size bounded.
    ///
    /// The adapter must drain `feed_bytes` until
    /// [`HandshakeEvent::HandshakeComplete`] is emitted before calling
    /// this method. Any post-handshake bytes already in the internal
    /// buffer are discarded; the adapter must re-buffer them (see Open
    /// question 2 in the scope doc for the `into_connection_with_remainder`
    /// shape that avoids this in v0.2).
    pub fn into_connection(self) -> Result<Connection, Box<Handshake>> {
        todo!()
    }
}
