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
//!
//! Wire framing: every handshake message is wrapped in a length prefix whose
//! width depends on the transport. Plaintext dist uses a 2-byte prefix
//! (`{packet, 2}` per `inet_tcp_dist.erl:143`). TLS dist uses a 4-byte
//! prefix (`{packet, 4}` per `inet_tls_dist.erl:657` initiator and
//! `inet_tls_dist.erl:367` acceptor). The [`Framing`] enum captures the
//! choice; callers pass it to [`Handshake::initiate`] / [`Handshake::accept`].
//! This is distinct from the 4-byte prefix used by the post-handshake
//! message stream (which is always 4-byte on both transports).
//! Reference: `erl_dist_protocol.md` "Handshake protocol".

use erly_symbols::NodeName;
use md5::{Digest, Md5};
use std::{fmt, future::Future, pin::Pin, sync::Arc};

use crate::{
    AuthStage, CloseReason, Connection, CookieResolverError, DFlag, DFlags, DistError,
    HandshakeIdentity, HandshakeRole, PeerInfo,
};

/// Select the cookie for an inbound peer immediately before its challenge.
///
/// `None` retains the construction cookie. `Some("")` selects the empty
/// cookie and still performs ordinary challenge authentication. A typed failure
/// closes the handshake before challenge publication, without construction-cookie
/// fallback.
pub type AcceptCookieFuture =
    Pin<Box<dyn Future<Output = Result<Option<String>, CookieResolverError>> + Send>>;

/// An asynchronous cookie query for one inbound peer whose distribution
/// name has been parsed from the wire (or assigned for a dynamic peer).
/// The adapter owns and awaits the returned future before resuming the
/// handshake. Distribution authentication itself happens later: the cookie
/// selected here is first exercised when the peer's challenge reply is
/// verified.
pub type AcceptCookieResolver = Arc<dyn Fn(NodeName) -> AcceptCookieFuture + Send + Sync>;

/// Correctness-bound cap on the declared body length of a handshake frame.
///
/// Handshake frames are known-small: `send_name`, `send_challenge`,
/// `send_challenge_reply`, and `send_challenge_ack` are all well under a few
/// KiB (a node name capped at 255 codepoints plus fixed header fields).
/// Accepting an arbitrarily large declared length would drive an unbounded
/// allocation before any body bytes are read.
///
/// 64 KiB is a generous but finite bound. This mirrors the post-handshake
/// `MAX_FRAME_LEN` guard in `Connection` and is a correctness bound, not a
/// resource or DoS limit.
pub const MAX_HANDSHAKE_FRAME_LEN: usize = 64 * 1024;

// Tag bytes for handshake message types (matching dist_util.erl).
const TAG_SEND_NAME: u8 = b'N';
const TAG_STATUS: u8 = b's';
const TAG_SEND_CHALLENGE: u8 = b'N'; // same tag as send_name; distinguished by state
const TAG_CHALLENGE_REPLY: u8 = b'r';
const TAG_CHALLENGE_ACK: u8 = b'a';
const TAG_LEGACY_SEND_NAME: u8 = b'n';

/// The named mandatory flags erly models, reported per-flag as
/// `MissingMandatoryFlag` for caller-actionable diagnostics.
///
/// This is the subset of [`DFLAG_DIST_MANDATORY`] whose bits map to a named
/// [`DFlag`] variant. The full mandatory set (including the legacy always-on
/// bits) is enforced via `DFLAG_DIST_MANDATORY`; this slice is for producing
/// human-readable diagnostic messages.
///
/// Exported so that the transport adapter modules of this crate
/// (`erly_dist::blocking` and friends) can import it for per-bit display
/// rather than maintaining local copies.
pub const NAMED_MANDATORY_FLAGS: &[DFlag] = &[
    DFlag::Handshake23,
    DFlag::UnlinkId,
    DFlag::V4Nc,
    DFlag::BigCreation,
    DFlag::NewFunTags,
];

/// The flags that were individually mandatory in OTP 25
/// (`MANDATORY_DFLAGS_25` in `dist.hrl`), sourced verbatim from
/// `erts/emulator/beam/dist.h:DFLAG_DIST_MANDATORY_25`.
///
/// One authoritative copy: the full mandatory set below and the
/// `DFLAG_MANDATORY_25_DIGEST` shorthand expansion both derive from it, so
/// the two can never drift apart.
const DFLAG_DIST_MANDATORY_25: u64 = 0x04          // DFLAG_EXTENDED_REFERENCES
    | 0x10        // DFLAG_FUN_TAGS
    | 0x100       // DFLAG_EXTENDED_PIDS_PORTS
    | 0x1_0000    // DFLAG_UTF8_ATOMS
    | 0x80        // DFLAG_NEW_FUN_TAGS
    | 0x4_0000    // DFLAG_BIG_CREATION
    | 0x800       // DFLAG_NEW_FLOATS
    | 0x2_0000    // DFLAG_MAP_TAG
    | 0x200       // DFLAG_EXPORT_PTR_TAG
    | 0x400       // DFLAG_BIT_BINARIES
    | 0x0100_0000; // DFLAG_HANDSHAKE_23

/// OTP's full mandatory distribution-capability flag set.
///
/// `DFLAG_DIST_MANDATORY = DFLAG_DIST_MANDATORY_25 | DFLAG_DIST_MANDATORY_26`
/// (`erts/emulator/beam/dist.h:80-98`). Values sourced verbatim from OTP.
///
/// Enforced against the peer's flags **after** `expand_mandatory_25_flag`:
/// a peer may assert the OTP-25 set via `DFLAG_MANDATORY_25_DIGEST` shorthand
/// rather than setting the individual bits; expansion normalises both before
/// the check.
///
/// Exported as the canonical admission mask so that the transport adapter
/// modules of this crate can surface it without maintaining local copies.
pub const DFLAG_DIST_MANDATORY: u64 = DFLAG_DIST_MANDATORY_25
    // DFLAG_DIST_MANDATORY_26
    | 0x4_0000_0000 // DFLAG_V4_NC
    | 0x0200_0000; // DFLAG_UNLINK_ID

// Per `dist.h` `DFLAG_DIST_REJECTABLE`, the atom-cache and fragment flags
// are negotiated as `peer & local`: a feature is usable only if both sides
// offered it. Whether our own offer includes them is decided by whichever
// `DFlags` the caller puts in the [`HandshakeIdentity`] -- the default
// offer is defined in `dflags.rs` (`DFlags::default`). There is no explicit
// reject step: a peer that sets a flag we did not offer simply sees the
// intersection clear the bit, and a conforming peer will not use the
// feature on the wire. This mirrors OTP's `dist_util.erl` behaviour.

/// Handshake-stage packet-length framing.
///
/// OTP uses different packet sizes for the dist handshake depending on
/// the transport:
///
/// - Plaintext (`inet_tcp_dist`): `{packet, 2}` -- a 2-byte big-endian
///   length prefix. Reference: `lib/kernel/src/inet_tcp_dist.erl:143`.
/// - TLS (`inet_tls_dist`): `{packet, 4}` -- a 4-byte big-endian
///   length prefix. Reference: `lib/ssl/src/inet_tls_dist.erl:657`
///   (initiator) and `inet_tls_dist.erl:367` (acceptor).
///
/// The post-handshake `Connection` always uses 4-byte framing on both
/// transports; this enum applies only to the handshake stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    /// 2-byte big-endian length prefix. Used by plaintext dist
    /// (`inet_tcp_dist`, `{packet, 2}`).
    Packet2,
    /// 4-byte big-endian length prefix. Used by TLS dist
    /// (`inet_tls_dist`, `{packet, 4}`).
    Packet4,
}

impl Framing {
    /// Number of bytes in the length-prefix for this framing variant.
    pub fn prefix_len(self) -> usize {
        match self {
            Framing::Packet2 => 2,
            Framing::Packet4 => 4,
        }
    }

    /// Decode the frame length from the leading bytes of `buf`.
    ///
    /// Returns `None` if `buf` is shorter than `prefix_len()`.
    pub fn decode_len(self, buf: &[u8]) -> Option<usize> {
        match self {
            Framing::Packet2 => {
                if buf.len() < 2 {
                    return None;
                }
                Some(u16::from_be_bytes([buf[0], buf[1]]) as usize)
            }
            Framing::Packet4 => {
                if buf.len() < 4 {
                    return None;
                }
                Some(u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize)
            }
        }
    }

    /// Prepend the length prefix for `body`, producing a framed packet.
    ///
    /// Panics if `body.len()` would not fit in the configured prefix width.
    /// Handshake frames are small in practice (atom names, fixed-size
    /// digests, flags); this assert documents the boundary in every build
    /// profile rather than masking it with a silent `as` truncation.
    pub fn frame(self, body: &[u8]) -> Vec<u8> {
        let body_len = body.len();
        match self {
            Framing::Packet2 => {
                assert!(
                    body_len <= u16::MAX as usize,
                    "Packet2 handshake frame body of {body_len} bytes exceeds u16::MAX",
                );
                let prefix = (body_len as u16).to_be_bytes();
                let mut buf = Vec::with_capacity(2 + body_len);
                buf.extend_from_slice(&prefix);
                buf.extend_from_slice(body);
                buf
            }
            Framing::Packet4 => {
                assert!(
                    body_len <= u32::MAX as usize,
                    "Packet4 handshake frame body of {body_len} bytes exceeds u32::MAX",
                );
                let prefix = (body_len as u32).to_be_bytes();
                let mut buf = Vec::with_capacity(4 + body_len);
                buf.extend_from_slice(&prefix);
                buf.extend_from_slice(body);
                buf
            }
        }
    }
}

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
    /// Status `alive` received; awaiting a [`Handshake::resolve_alive`] call.
    ///
    /// The machine is paused: the acceptor is asking whether to replace the
    /// existing connection. The caller decides by calling `resolve_alive`:
    /// `true` claims the existing connection and continues with
    /// [`AwaitingChallenge`](Self::AwaitingChallenge); `false` sends `"sfalse"` and transitions to
    /// `Failed(ConnectionAliveDeclined)`.
    ///
    /// Reference: `dist_util.erl` `recv_status` ~line 1070 and
    /// `recv_status_reply` ~line 1092.
    AwaitingAliveDecision,
    /// A dynamic local name was proposed; awaiting
    /// [`Handshake::resolve_dynamic_name`].
    ///
    /// The machine has validated the acceptor's `named:` status but has not
    /// adopted the proposed name or creation. It remains paused before the
    /// challenge so a caller can reserve or reject the exact identity.
    AwaitingDynamicNameDecision,

    // ---- Acceptor path ----
    /// Start state for the acceptor; awaiting the initiator's `send_name`.
    AwaitingName,
    /// Dynamic-name `send_name` parsed; awaiting
    /// [`Handshake::assign_dynamic_peer`].
    ///
    /// Dynamic-name peers send only a host string and require a `named:`
    /// status before the challenge. The state machine pauses here so the
    /// adapter can assign the concrete `name@host` and creation without
    /// fabricating an identity.
    AwaitingDynamicNameAssignment,
    /// The peer name is fixed; awaiting [`Handshake::resolve_accept_cookie`].
    AwaitingCookieSelection,
    /// Sent `send_status` + `send_challenge`; awaiting
    /// `recv_challenge_reply` from the initiator.
    AwaitingChallengeReply,
    /// Sent `send_status("alive")` to the initiator in the up_pending
    /// simultaneous-connect path; awaiting `recv_status_reply`.
    ///
    /// Entered automatically when the `recv_name` frame arrives on an
    /// acceptor that was marked via [`Handshake::mark_up_pending`]. The
    /// acceptor has sent `"alive"` on the wire and is waiting for the
    /// initiator to reply `"true"` (proceed with `send_challenge`) or
    /// `"false"` (abort with `PeerAbortedAlive`).
    ///
    /// Reference: `dist_util.erl` `do_alive/1` ~line 385-388 and
    /// `recv_status_reply/1` ~line 1092.
    AwaitingAliveReply,
    /// Challenge_reply validated on the up_pending path; awaiting a
    /// [`Handshake::resolve_pending`] call.
    ///
    /// The state machine is paused: OTP's `wait_pending/1` (~line 371-381 in
    /// `dist_util.erl`) sends `{wait_pending, Node}` to the kernel and blocks
    /// until the kernel confirms the old connection is dead before the ack is
    /// sent. In the sans-io model, the ack bytes and peer identity are stashed
    /// in the `Handshake` struct; the caller drives whatever coordination is
    /// needed, then calls `resolve_pending()` to emit `WriteBytes(ack)` +
    /// `HandshakeComplete`.
    ///
    /// Entered after [`AwaitingChallengeReply`](Self::AwaitingChallengeReply) processes a valid
    /// `recv_challenge_reply` when `up_pending` is set.
    ///
    /// Reference: `dist_util.erl:237-240` (up_pending branch before
    /// `send_challenge_ack`) and `dist_util.erl:371-381` (`wait_pending/1`).
    AwaitingPendingResolution,

    // ---- Terminal states ----
    /// The handshake completed successfully.
    Complete,
    /// The handshake failed with a typed error.
    Failed(DistError),
}

impl HandshakeState {
    fn is_terminal(&self) -> bool {
        matches!(self, Self::Complete | Self::Failed(_))
    }

    /// Returns `true` if the state machine is paused awaiting a caller
    /// decision via [`Handshake::resolve_alive`],
    /// [`Handshake::resolve_dynamic_name`],
    /// [`Handshake::assign_dynamic_peer`], [`Handshake::resolve_accept_cookie`],
    /// or [`Handshake::resolve_pending`].
    fn is_paused(&self) -> bool {
        matches!(
            self,
            Self::AwaitingAliveDecision
                | Self::AwaitingDynamicNameDecision
                | Self::AwaitingDynamicNameAssignment
                | Self::AwaitingCookieSelection
                | Self::AwaitingPendingResolution
        )
    }

    /// Returns `true` if the state machine is in [`HandshakeState::AwaitingAliveReply`]
    /// and must process the initiator's `recv_status_reply` frame.
    fn is_awaiting_alive_reply(&self) -> bool {
        matches!(self, Self::AwaitingAliveReply)
    }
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

    /// Query this final peer's cookie, then call [`Handshake::resolve_accept_cookie`].
    /// No challenge is published while the original handshake is paused.
    CookieSelection {
        /// The validated or assigned full peer name used for this query.
        peer: NodeName,
    },

    /// The handshake completed successfully.
    ///
    /// The adapter should call
    /// [`Handshake::into_connection_with_remainder`] to obtain the
    /// [`Connection`] driver together with any bytes buffered beyond the
    /// final handshake frame: a peer may pipeline the first post-handshake
    /// message into the same read as the `challenge_ack`, and the plain
    /// [`Handshake::into_connection`] discards that remainder.
    HandshakeComplete {
        /// Validated identity of the remote peer.
        peer: PeerInfo,
        /// The bitwise AND of local and peer flags after
        /// `expand_mandatory_25_flag` normalisation
        /// (`dist_util.erl`).
        negotiated_flags: DFlags,
    },

    /// The acceptor proposed a dynamic local name (`DFLAG_NAME_ME`
    /// / `'named:'` status branch).
    ///
    /// The proposal has been validated but is not yet part of the local
    /// identity. The state machine pauses in
    /// [`HandshakeState::AwaitingDynamicNameDecision`]; call
    /// [`Handshake::resolve_dynamic_name`] to accept or reject it.
    DynamicNameProposed {
        /// The node name proposed by the acceptor.
        name: NodeName,
        /// The creation value proposed along with the name.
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

    /// Local cookie bytes could not be encoded for OTP's digest algorithm.
    ///
    /// OTP's `gen_digest/2` treats cookie characters as Latin-1 bytes. A
    /// cookie containing a code point above U+00FF cannot be represented and
    /// authentication fails before a peer digest can be compared.
    ///
    /// Emitted before `AuthFailed { stage }` and the terminal `Closed` event.
    CookieEncodingError {
        /// Which handshake stage attempted to compute the digest.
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

    /// The acceptor reported that a connection from this node is already
    /// active.
    ///
    /// The state machine transitions to
    /// [`HandshakeState::AwaitingAliveDecision`] and pauses. The adapter
    /// must call [`Handshake::resolve_alive`] to proceed:
    ///
    /// - `resolve_alive(true)` -- claim/replace the existing connection;
    ///   emits `WriteBytes("strue")` and continues to
    ///   [`HandshakeState::AwaitingChallenge`].
    /// - `resolve_alive(false)` -- decline; emits `WriteBytes("sfalse")`
    ///   and transitions to `Failed(ConnectionAliveDeclined)`.
    ///
    /// Reference: `dist_util.erl` `recv_status` ~1070 and
    /// `recv_status_reply` ~1092.
    StatusAlive {
        /// The peer node name the acceptor reported as already connected.
        peer: NodeName,
    },

    /// The acceptor entered the simultaneous-connect up_pending path.
    ///
    /// Emitted on an acceptor marked via [`Handshake::mark_up_pending`] when
    /// the `recv_name` frame arrives. The same call emits a
    /// [`HandshakeEvent::WriteBytes`] request carrying the `"alive"` status
    /// immediately before this event; the adapter performs that write, and
    /// the machine itself records no completion for it. The state machine
    /// transitions to [`HandshakeState::AwaitingAliveReply`] and processes
    /// the initiator's reply frame automatically; this event carries the
    /// peer's identity for the caller's bookkeeping. No further resolution
    /// call is required.
    ///
    /// Reference: `dist_util.erl` `mark_pending/1` ~line 326-368,
    /// `up_pending` branch, and `do_alive/1` ~line 385-388.
    AcceptorUpPending {
        /// The connecting node's name and creation as parsed from
        /// `send_name`. Flags are not carried here; the negotiated flag
        /// set arrives with [`HandshakeEvent::HandshakeComplete`].
        peer: PeerInfo,
    },

    /// The acceptor has validated `recv_challenge_reply` on the up_pending
    /// path and is waiting for the caller to coordinate the death of the
    /// old connection before the wire-level ack is sent.
    ///
    /// The state machine transitions to
    /// [`HandshakeState::AwaitingPendingResolution`] and pauses. The
    /// caller must perform whatever coordination is needed (e.g. signal
    /// the old connection's teardown, wait for a kernel acknowledgment),
    /// then call [`Handshake::resolve_pending`] to emit `WriteBytes(ack)` +
    /// [`HandshakeEvent::HandshakeComplete`] and transition to
    /// [`HandshakeState::Complete`].
    ///
    /// Mirrors OTP's `wait_pending/1` (~line 371-381 in `dist_util.erl`),
    /// which sends `{wait_pending, Node}` to the kernel and blocks on
    /// `{Kernel, pending}` before calling `send_challenge_ack`. In the
    /// sans-io model, the caller drives this coordination; the state
    /// machine holds the stashed ack bytes until `resolve_pending` is called.
    ///
    /// Reference: `dist_util.erl:237-240` (the up_pending branch before
    /// `send_challenge_ack`) and `dist_util.erl:371-381` (`wait_pending/1`).
    WaitPending {
        /// The peer node name; passed so the caller knows which node's old
        /// connection to coordinate teardown for (mirrors the `Node` argument
        /// in OTP's `{wait_pending, Node}` kernel message).
        peer_name: NodeName,
    },

    /// The acceptor received a `send_name` from a dynamic-name initiator
    /// (`DFLAG_NAME_ME`).
    ///
    /// Dynamic-name initiators send only their host in the name field of
    /// `send_name` (OTP `dist_util.erl:784-790`). The acceptor is responsible
    /// for assigning the full node name (via `epmd` registration or an
    /// internal counter). In the sans-io model, the name field carries only a
    /// raw host string; the caller decides what full name to assign.
    ///
    /// After emitting this event the state machine pauses in
    /// [`HandshakeState::AwaitingDynamicNameAssignment`]. The adapter must
    /// call [`Handshake::assign_dynamic_peer`] with the concrete `name@host`
    /// and creation to emit the `named:` status and continue the challenge.
    ///
    /// Reference: `dist_util.erl` `recv_name_new/2` ~line 784-790,
    /// `name_type/1`, and `dist_util.erl:248` `NameType = dynamic`.
    DynamicPeerName {
        /// The raw host string sent by the dynamic-name initiator.
        host: String,
        /// The creation value the dynamic initiator sent (always 0 per OTP
        /// `dist_util.erl:696`; preserved here for completeness).
        creation: u32,
        /// The full `DFlags` the dynamic initiator announced.
        peer_flags: DFlags,
    },

    /// The peer closed the connection mid-handshake.
    Closed {
        /// The reason the connection closed.
        reason: CloseReason,
    },

    /// The peer's `recv_status` body was not one of the recognised status
    /// strings (`ok`, `ok_simultaneous`, `nok`, `not_allowed`, `alive`, or
    /// the `named:` prefix).
    ///
    /// Note: the status bytes are raw ASCII, not ETF terms.
    ///
    /// The state machine transitions to `Failed` and emits `Closed` as a
    /// second event in the same call.
    EarlyStatus {
        /// The raw status bytes: the body after the `'s'` tag was stripped.
        /// The framing-layer length prefix (2-byte or 4-byte, per the
        /// configured [`Framing`]) is already gone as well.
        status: Vec<u8>,
    },

    /// The MD5 digest computed locally did not match the digest the peer
    /// sent in `recv_challenge_reply` (acceptor side).
    ///
    /// Emitted alongside `AuthFailed { stage: ChallengeReply }` for
    /// finer-grained diagnostics. The compared digest values are
    /// deliberately not carried: the expected digest is derived from the
    /// cookie, so publishing it (in an event, a log, or `Debug` output)
    /// would let the holder of a challenge verify cookie guesses offline.
    /// [`AuthStage`](crate::AuthStage) and the typed
    /// [`DistError::BadCookieDigest`] carry the failure kind.
    ChallengeReplyMismatch,

    /// A required handshake flag was absent from the peer's announced flags.
    ///
    /// Emitted once, alongside the per-flag `MissingMandatoryFlag` events,
    /// carrying the first missing flag and the full peer-offered flag set.
    FlagNegotiationFailed {
        /// The first flag that was missing.
        missing: DFlag,
        /// The complete flag set the peer announced.
        peer_offered: DFlags,
    },
}

enum PendingAcceptCookie {
    Name { dynamic_peer: bool },
    Alive,
}

/// The distribution handshake state machine.
///
/// Construct via [`Handshake::initiate`] (outbound connection) or
/// [`Handshake::accept`] (inbound connection), then feed bytes with
/// [`Handshake::feed_bytes`] until [`HandshakeEvent::HandshakeComplete`]
/// is emitted. Finally, call [`Handshake::into_connection`] to obtain
/// the [`Connection`] driver.
///
/// The packet framing for the handshake stage is determined by the
/// [`Framing`] passed to the constructor. Plaintext dist uses
/// [`Framing::Packet2`]; TLS dist uses [`Framing::Packet4`]. The
/// framing is consumed inside `feed_bytes` and applied to every
/// outgoing `WriteBytes` event.
///
/// ## Simultaneous-connect (up_pending) acceptor path
///
/// When an existing connection from the peer is still alive and a new
/// connection arrives simultaneously, OTP's `dist_util` enters the
/// `up_pending` branch: the acceptor sends `send_status("alive")` to ask
/// the initiator whether to proceed, then waits for a `"true"`/`"false"`
/// reply before continuing with `send_challenge`.
///
/// To enable this path, call [`Handshake::mark_up_pending`] **before** any
/// bytes are fed via [`Handshake::feed_bytes`]. When the acceptor processes
/// `recv_name` in this mode it emits `WriteBytes("salive")` instead of
/// `WriteBytes("ok") + WriteBytes(challenge)` and transitions to
/// [`HandshakeState::AwaitingAliveReply`]. The state machine then processes
/// the initiator's reply frame automatically:
///
/// - `"strue"` -> emit `WriteBytes(challenge)` and continue normally.
/// - `"sfalse"` -> fail with [`DistError::PeerAbortedAlive`].
/// - Anything else -> fail with [`DistError::BadAliveReply`].
///
/// After the initiator's `"strue"` reply the handshake continues until
/// `recv_challenge_reply` is validated. At that point, instead of immediately
/// emitting `WriteBytes(ack)` + `HandshakeComplete`, the state machine emits
/// [`HandshakeEvent::WaitPending`] and transitions to
/// [`HandshakeState::AwaitingPendingResolution`]. The caller calls
/// [`Handshake::resolve_pending`] once it has coordinated teardown of the old
/// connection; `resolve_pending` emits the stashed `WriteBytes(ack)` +
/// `HandshakeComplete` and transitions to [`HandshakeState::Complete`].
///
/// Reference: `dist_util.erl` `mark_pending/1` ~326-368, `do_alive/1`
/// ~385-388, `recv_status_reply/1` ~1092-1110, `wait_pending/1` ~371-381,
/// and the up_pending branch at ~237-240.
pub struct Handshake {
    /// Initiator or acceptor. Stored for inspection / debugging; the state
    /// machine branches on `state`, not `role`.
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
    defer_accept_cookie: bool,
    pending_accept_cookie: Option<PendingAcceptCookie>,
    /// The challenge value this node generated (`gen_challenge()`).
    challenge_sent: Option<u32>,
    /// Packet framing for the handshake stage. Plaintext uses `Packet2`;
    /// TLS uses `Packet4`. Set at construction; immutable thereafter.
    framing: Framing,
    /// Partial-frame accumulator. `feed_bytes` buffers incomplete frames here.
    buffer: Vec<u8>,
    /// When `true`, the acceptor's `handle_recv_name` sends `"alive"` instead
    /// of `"ok"` + challenge and transitions to `AwaitingAliveReply`.
    ///
    /// Set via [`Handshake::mark_up_pending`] before feeding any bytes.
    /// Has no effect on the initiator path.
    up_pending: bool,
    /// When `true`, the acceptor's `handle_recv_name` sends
    /// `"ok_simultaneous"` instead of `"ok"` before the normal challenge.
    allow_simultaneous: bool,
    /// Set when the acceptor's `handle_recv_name` detects a dynamic-name
    /// initiator (`DFLAG_NAME_ME`): holds the raw host string the initiator
    /// sent in place of a full `name@host`. A `DynamicPeerName` event is
    /// emitted and this field is set; the machine pauses in
    /// [`HandshakeState::AwaitingDynamicNameAssignment`] until the adapter
    /// supplies a concrete identity via [`Handshake::assign_dynamic_peer`],
    /// after which the acceptor continuation emits the `named:` status and
    /// the challenge. Until assignment, no synthesised name exists: the
    /// caller uses the host carried by the `DynamicPeerName` event to pick
    /// the real name.
    ///
    /// `None` for static-name initiators and all initiator-side handshakes.
    peer_dynamic_host: Option<String>,
    /// Stashed dynamic-name peer details while the acceptor waits for an
    /// assigned full node identity.
    dynamic_peer_pending: Option<DynamicPeerPending>,
    /// Stashed local dynamic-name proposal while the initiator waits for an
    /// explicit admission decision.
    dynamic_name_pending: Option<DynamicNamePending>,
    /// Stashed ack bytes and peer identity waiting for [`Handshake::resolve_pending`].
    ///
    /// Set when `handle_challenge_reply` validates the digest on the up_pending
    /// path and transitions to [`HandshakeState::AwaitingPendingResolution`].
    /// Consumed and cleared by `resolve_pending`.
    pending_resolution: Option<PendingResolution>,
}

impl fmt::Debug for Handshake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The machine's own role is the single role shown here. The local
        // identity also carries a caller-supplied `HandshakeRole` that can
        // disagree with it, so its name, creation and flags are printed
        // individually without the role field.
        f.debug_struct("Handshake")
            .field("role", &self.role)
            .field("state", &self.state)
            .field("buffer_len", &self.buffer.len())
            .field("local_name", &self.local.node_name)
            .field("local_creation", &self.local.creation())
            .field("local_dflags", &self.local.dflags)
            .field("peer_name", &self.peer_name)
            .field("peer_creation", &self.peer_creation)
            .field("peer_flags", &self.peer_flags)
            .field("framing", &self.framing)
            .finish_non_exhaustive()
    }
}

/// Data stashed when the up_pending path reaches `AwaitingPendingResolution`.
///
/// Holds everything needed to emit `WriteBytes(ack)` + `HandshakeComplete`
/// once the caller calls [`Handshake::resolve_pending`].
#[derive(Debug)]
struct PendingResolution {
    ack_bytes: Vec<u8>,
    peer: PeerInfo,
    negotiated_flags: DFlags,
}

#[derive(Debug)]
struct DynamicPeerPending {
    host: String,
}

#[derive(Debug)]
struct DynamicNamePending {
    name: NodeName,
    creation: u32,
}

impl Handshake {
    /// Construct an outbound (initiator) handshake state machine.
    ///
    /// Returns the `Handshake` and the initial wire bytes to send (a
    /// `'N'` `send_name` packet per `erl_dist_protocol.md`).
    ///
    /// `framing` selects the packet-length prefix width for the
    /// handshake stage: [`Framing::Packet2`] for plaintext dist
    /// (`inet_tcp_dist`, `{packet, 2}`), [`Framing::Packet4`] for TLS
    /// dist (`inet_tls_dist`, `{packet, 4}`).
    ///
    /// `peer_creation` is accepted for API compatibility but carries no
    /// information: the wire bytes the initiator sends do not include
    /// the peer's creation, and `PORT2_RESP` has no creation field.
    /// Pass `0`.
    ///
    /// Reference: `dist_util.erl` `send_name` and `dist.h`
    /// `DFLAG_DIST_DEFAULT`.
    pub fn initiate(
        local: HandshakeIdentity,
        peer_name: NodeName,
        cookie: &str,
        peer_creation: u32,
        framing: Framing,
    ) -> (Handshake, Vec<u8>) {
        let challenge = gen_challenge();
        Self::initiate_with_challenge(local, peer_name, cookie, peer_creation, challenge, framing)
    }

    /// Construct an inbound (acceptor) handshake state machine.
    ///
    /// The returned `Handshake` is in [`HandshakeState::AwaitingName`];
    /// the adapter reads bytes from the socket and feeds them via
    /// [`Handshake::feed_bytes`].
    ///
    /// `framing` selects the packet-length prefix width for the
    /// handshake stage: [`Framing::Packet2`] for plaintext dist
    /// (`inet_tcp_dist`, `{packet, 2}`), [`Framing::Packet4`] for TLS
    /// dist (`inet_tls_dist`, `{packet, 4}`).
    ///
    /// The local capability flags advertised in `send_challenge` come
    /// from `local.dflags`; pre-set them on the [`HandshakeIdentity`]
    /// before calling `accept`.
    ///
    /// Reference: `dist_util.erl` accept-side sequence.
    pub fn accept(local: HandshakeIdentity, cookie: &str, framing: Framing) -> Handshake {
        let challenge = gen_challenge();
        Self::accept_with_challenge(local, cookie, challenge, framing)
    }

    /// Pause before the acceptor challenge for an adapter-owned cookie query.
    ///
    /// The event contains the validated final peer name, including an assigned
    /// dynamic name. Accepted alive exchanges pause at the same boundary.
    #[must_use]
    pub fn with_deferred_accept_cookie(mut self) -> Self {
        self.defer_accept_cookie = true;
        self
    }

    /// Resume the original pending cookie query exactly once.
    ///
    /// `None` keeps the construction cookie; an empty selected cookie remains
    /// valid. Failure closes before challenge publication. Calls outside the
    /// pending state do nothing and cannot replace an already selected cookie.
    ///
    /// A selected cookie's encodability (Latin-1, per OTP's digest formula)
    /// is first exercised when the peer's challenge reply is verified, not
    /// at this call: OTP also publishes its challenge before computing the
    /// first digest, so a cookie that cannot be represented fails the
    /// session at the same protocol stage here as there.
    pub fn resolve_accept_cookie(
        &mut self,
        result: Result<Option<String>, CookieResolverError>,
    ) -> Vec<HandshakeEvent> {
        if !matches!(self.state, HandshakeState::AwaitingCookieSelection) {
            return Vec::new();
        }
        let pending = self
            .pending_accept_cookie
            .take()
            .expect("a pending cookie event retains its original continuation");
        match result {
            Ok(Some(cookie)) => self.cookie = cookie,
            Ok(None) => {}
            Err(source) => return self.fail_closed(|| DistError::CookieResolution { source }),
        }
        let mut events = match pending {
            PendingAcceptCookie::Name { dynamic_peer } => {
                self.finish_acceptor_after_cookie(dynamic_peer)
            }
            PendingAcceptCookie::Alive => vec![self.acceptor_challenge_event()],
        };
        events.extend(self.feed_bytes(&[]));
        events
    }

    /// Feed bytes from the socket into the handshake state machine.
    ///
    /// Buffers partial frames internally, using the [`Framing`] configured
    /// at construction. Returns zero or more events per call; the adapter
    /// processes each in order.
    ///
    /// Bytes are consumed from `bytes` as complete handshake packets are
    /// parsed; any trailing bytes beyond the last complete packet are
    /// retained in the internal buffer.
    ///
    /// # Input custody
    ///
    /// A failed machine accepts no further input: [`Handshake::feed_bytes`]
    /// returns immediately without buffering, mirroring
    /// [`Connection::feed_bytes`](crate::Connection::feed_bytes), so nothing
    /// accumulates against a dead exchange. A completed machine keeps
    /// buffering, because bytes fed after
    /// [`HandshakeEvent::HandshakeComplete`] may already belong to the
    /// post-handshake stream and are handed to the connection by
    /// [`Handshake::into_connection_with_remainder`]. A paused machine keeps
    /// buffering so the frames that arrive while the adapter resolves the
    /// pause are not lost.
    pub fn feed_bytes(&mut self, bytes: &[u8]) -> Vec<HandshakeEvent> {
        if matches!(self.state, HandshakeState::Failed(_)) {
            return Vec::new();
        }

        // Keep the accumulator local so handlers can mutate the handshake
        // while frame bodies borrow directly from it. Advance a cursor across
        // complete frames and compact any unread suffix once before returning.
        let mut buffer = std::mem::take(&mut self.buffer);
        buffer.extend_from_slice(bytes);
        let mut events = Vec::new();
        let mut consumed = 0;

        loop {
            if self.state.is_terminal() || self.state.is_paused() {
                break;
            }
            let unread = &buffer[consumed..];

            // AwaitingAliveReply: the acceptor has sent "alive" and is waiting
            // for the initiator's reply frame. Process it inline (not paused;
            // the reply arrives as a normal framed packet).
            if self.state.is_awaiting_alive_reply() {
                let prefix = self.framing.prefix_len();
                let frame_len = match self.framing.decode_len(unread) {
                    Some(n) => n,
                    None => break,
                };
                if frame_len > MAX_HANDSHAKE_FRAME_LEN {
                    events.extend(self.fail_closed(|| DistError::HandshakeFrameTooLarge {
                        len: frame_len,
                        max: MAX_HANDSHAKE_FRAME_LEN,
                    }));
                    break;
                }
                if unread.len() < prefix + frame_len {
                    break;
                }
                let frame_end = consumed + prefix + frame_len;
                let body = &buffer[consumed + prefix..frame_end];
                consumed = frame_end;
                let new_events = self.handle_alive_reply(body);
                events.extend(new_events);
                continue;
            }
            let prefix = self.framing.prefix_len();
            // Need at least `prefix` bytes for the length header.
            let frame_len = match self.framing.decode_len(unread) {
                Some(n) => n,
                None => break,
            };
            // Correctness-bound cap: reject declared lengths that exceed
            // MAX_HANDSHAKE_FRAME_LEN before buffering the body.
            // Mirrors the post-handshake MAX_FRAME_LEN guard in Connection.
            if frame_len > MAX_HANDSHAKE_FRAME_LEN {
                events.extend(self.fail_closed(|| DistError::HandshakeFrameTooLarge {
                    len: frame_len,
                    max: MAX_HANDSHAKE_FRAME_LEN,
                }));
                break;
            }
            // Need length prefix + frame body.
            if unread.len() < prefix + frame_len {
                break;
            }

            let frame_end = consumed + prefix + frame_len;
            let body = &buffer[consumed + prefix..frame_end];
            consumed = frame_end;

            if body.is_empty() {
                // Zero-length handshake frame is unexpected; treat as bad message.
                events.extend(self.fail_closed(|| DistError::BadHandshakeMessage {
                    tag: 0,
                    expected: b"N/s/r/a",
                }));
                break;
            }

            let tag = body[0];
            let new_events = self.process_frame(tag, &body[1..]);
            events.extend(new_events);
        }

        if consumed == buffer.len() {
            buffer.clear();
        } else if consumed != 0 {
            let remaining = buffer.len() - consumed;
            buffer.copy_within(consumed.., 0);
            buffer.truncate(remaining);
        }
        if matches!(self.state, HandshakeState::Failed(_)) {
            // A frame in this batch failed: drop the unread remainder
            // instead of restoring it, matching the failed-input gate.
            buffer.clear();
        }
        self.buffer = buffer;
        events
    }

    /// Consume the handshake and return the post-handshake [`Connection`]
    /// driver together with any bytes that were buffered beyond the final
    /// handshake frame.
    ///
    /// Returns `Ok((Connection, remainder))` if the state machine reached
    /// [`HandshakeState::Complete`]; returns `Err(Box<Handshake>)` if the
    /// handshake is not yet complete.
    ///
    /// `remainder` is the slice of bytes that were fed via
    /// [`Handshake::feed_bytes`] but belong to the post-handshake message
    /// stream.  This arises when the peer pipelines the first dist message
    /// in the same TCP segment as the final `challenge_ack` frame: the
    /// initiator's read loop pulls a 4096-byte chunk that may contain both
    /// the `challenge_ack` and the first post-handshake frame.  The adapter
    /// must feed `remainder` into the returned `Connection` before entering
    /// the steady-state read loop, so no pipelined messages are lost.
    ///
    /// The adapter must drain `feed_bytes` until
    /// [`HandshakeEvent::HandshakeComplete`] is emitted before calling
    /// this method.
    pub fn into_connection_with_remainder(self) -> Result<(Connection, Vec<u8>), Box<Handshake>> {
        if matches!(self.state, HandshakeState::Complete) {
            let negotiated_flags = self.negotiated_flags();
            // peer_creation is set during the recv_challenge / recv_name
            // path before the state transitions to Complete, so this is an
            // invariant guard rather than a fallback.
            let peer_creation = self
                .peer_creation
                .expect("peer_creation set before HandshakeState::Complete");
            let connection =
                Connection::from_handshake(negotiated_flags, self.local.creation(), peer_creation);
            Ok((connection, self.buffer))
        } else {
            Err(Box::new(self))
        }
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
    /// buffer are discarded; use [`Handshake::into_connection_with_remainder`]
    /// to preserve them when the peer pipelines post-handshake data in the
    /// same segment as `challenge_ack`.
    pub fn into_connection(self) -> Result<Connection, Box<Handshake>> {
        self.into_connection_with_remainder()
            .map(|(conn, _remainder)| conn)
    }

    /// Resolve the `StatusAlive` pause: commit to claiming or declining an
    /// existing connection.
    ///
    /// Must only be called after [`HandshakeEvent::StatusAlive`] is emitted
    /// and the state machine is in [`HandshakeState::AwaitingAliveDecision`].
    /// Calling it in any other state is a no-op (returns an empty event list
    /// and leaves state unchanged).
    ///
    /// - `accept == true`: the caller claims/replaces the existing connection.
    ///   Emits `WriteBytes("strue")` and transitions to
    ///   [`HandshakeState::AwaitingChallenge`]; the handshake continues
    ///   normally.
    /// - `accept == false`: the caller declines the takeover.
    ///   Emits `WriteBytes("sfalse")` and transitions to
    ///   `Failed(ConnectionAliveDeclined)`.
    ///
    /// Reference: `dist_util.erl` `recv_status_reply` ~line 1092 --
    /// `"true"` and `"false"` are the only valid reply strings; the acceptor
    /// shuts down the peer on any other value.
    pub fn resolve_alive(&mut self, accept: bool) -> Vec<HandshakeEvent> {
        if !matches!(self.state, HandshakeState::AwaitingAliveDecision) {
            return vec![];
        }
        if accept {
            let reply = self.framed(&encode_send_status_body(b"true"));
            self.state = HandshakeState::AwaitingChallenge;
            vec![HandshakeEvent::WriteBytes(reply)]
        } else {
            let reply = self.framed(&encode_send_status_body(b"false"));
            self.state = HandshakeState::Failed(DistError::ConnectionAliveDeclined);
            vec![HandshakeEvent::WriteBytes(reply)]
        }
    }

    /// Accept or reject the dynamic local identity proposed by the peer.
    ///
    /// Must only be called after [`HandshakeEvent::DynamicNameProposed`] while
    /// the state machine is in
    /// [`HandshakeState::AwaitingDynamicNameDecision`]. Calling it in any
    /// other state is a no-op.
    ///
    /// Acceptance adopts the exact proposed name and creation, then resumes
    /// challenge processing. If the challenge arrived in the same read as the
    /// proposal, the returned events include those produced from the already
    /// buffered challenge.
    ///
    /// Rejection transitions to a typed failed state and emits no wire bytes.
    /// The distribution protocol has no response for declining a `named:`
    /// proposal, so the adapter should close the transport.
    pub fn resolve_dynamic_name(&mut self, accept: bool) -> Vec<HandshakeEvent> {
        if !matches!(self.state, HandshakeState::AwaitingDynamicNameDecision) {
            return vec![];
        }
        let pending = self
            .dynamic_name_pending
            .take()
            .expect("dynamic_name_pending set when entering AwaitingDynamicNameDecision");

        if !accept {
            self.state = HandshakeState::Failed(DistError::DynamicNameRejected {
                name: pending.name,
                creation: pending.creation,
            });
            return vec![];
        }

        self.local.assign_dynamic(pending.name, pending.creation);
        self.state = HandshakeState::AwaitingChallenge;
        self.feed_bytes(&[])
    }

    /// Returns `true` if the state machine is in
    /// [`HandshakeState::AwaitingPendingResolution`].
    ///
    /// Useful for adapters that need to detect the paused state and drive
    /// their own kernel-coordination logic before calling
    /// [`Handshake::resolve_pending`].
    pub fn is_awaiting_pending_resolution(&self) -> bool {
        matches!(self.state, HandshakeState::AwaitingPendingResolution)
    }

    /// Resume after the `WaitPending` coordination pause on the up_pending path.
    ///
    /// Must only be called after [`HandshakeEvent::WaitPending`] is emitted and
    /// the state machine is in
    /// [`HandshakeState::AwaitingPendingResolution`]. Calling it in any other
    /// state is a no-op (returns an empty event list and leaves state unchanged).
    ///
    /// Emits `WriteBytes(ack)` followed by `HandshakeComplete { peer, negotiated_flags }`,
    /// then transitions the state machine to [`HandshakeState::Complete`].
    ///
    /// Mirrors OTP's `wait_pending/1` return (~line 381 in `dist_util.erl`),
    /// which unblocks after the kernel sends `{Kernel, pending}` and then falls
    /// through to `send_challenge_ack`. In the sans-io model, `resolve_pending`
    /// is called by the caller once its own coordination is complete.
    ///
    /// Reference: `dist_util.erl:237-240` and `dist_util.erl:371-381`.
    pub fn resolve_pending(&mut self) -> Vec<HandshakeEvent> {
        if !matches!(self.state, HandshakeState::AwaitingPendingResolution) {
            return vec![];
        }
        let PendingResolution {
            ack_bytes,
            peer,
            negotiated_flags,
        } = self
            .pending_resolution
            .take()
            .expect("pending_resolution set when entering AwaitingPendingResolution");
        self.state = HandshakeState::Complete;
        vec![
            HandshakeEvent::WriteBytes(ack_bytes),
            HandshakeEvent::HandshakeComplete {
                peer,
                negotiated_flags,
            },
        ]
    }

    /// Signal that this acceptor handshake should enter the up_pending
    /// simultaneous-connect path.
    ///
    /// Takes effect only while the state machine is still in
    /// [`HandshakeState::AwaitingName`]; in any later state it is a no-op.
    /// Note that feeding an incomplete packet leaves the machine in
    /// `AwaitingName`, so the reliable boundary is the state, not whether
    /// bytes have been fed: configure the mode before the first
    /// `feed_bytes` call.
    ///
    /// When `mark_up_pending` has been called, the next `recv_name` frame will
    /// cause the state machine to:
    ///
    /// 1. Emit `WriteBytes("salive")` (the `"alive"` status telling the
    ///    initiator it must reply before the handshake continues).
    /// 2. Transition to [`HandshakeState::AwaitingAliveReply`].
    /// 3. Parse the initiator's reply frame automatically:
    ///    - `"strue"` -> emit `WriteBytes(challenge)` and continue normally.
    ///    - `"sfalse"` -> fail with [`DistError::PeerAbortedAlive`].
    ///    - Anything else -> fail with [`DistError::BadAliveReply`].
    ///
    /// Reference: `dist_util.erl` `mark_pending/1` `up_pending` branch ~326
    /// and `do_alive/1` ~385-388.
    pub fn mark_up_pending(&mut self) {
        if matches!(self.state, HandshakeState::AwaitingName) {
            self.up_pending = true;
        }
    }

    /// Signal that this acceptor handshake should send
    /// `"ok_simultaneous"` before continuing with the normal challenge path.
    ///
    /// Takes effect only while the state machine is still in
    /// [`HandshakeState::AwaitingName`]; in any later state it is a no-op.
    /// As with [`Handshake::mark_up_pending`], the reliable boundary is the
    /// state (feeding an incomplete packet still leaves the machine in
    /// `AwaitingName`): configure the mode before the first `feed_bytes`
    /// call.
    pub fn mark_allow_simultaneous(&mut self) {
        if matches!(self.state, HandshakeState::AwaitingName) {
            self.allow_simultaneous = true;
        }
    }

    /// Assign a concrete node identity to an inbound dynamic-name peer.
    ///
    /// Must be called after [`HandshakeEvent::DynamicPeerName`] and while the
    /// state machine is paused in
    /// [`HandshakeState::AwaitingDynamicNameAssignment`]. The assigned name's
    /// host must match the host requested by the peer.
    pub fn assign_dynamic_peer(&mut self, name: NodeName, creation: u32) -> Vec<HandshakeEvent> {
        if !matches!(self.state, HandshakeState::AwaitingDynamicNameAssignment) {
            return vec![];
        }
        let Some(pending) = self.dynamic_peer_pending.take() else {
            return self.fail_closed(|| DistError::BadFraming {
                reason: "dynamic-name assignment missing pending peer details",
            });
        };
        if name.host() != pending.host {
            return self.fail_closed(|| DistError::BadFraming {
                reason: "dynamic-name assignment host does not match requested host",
            });
        }

        self.peer_name = Some(name.clone());
        self.peer_creation = Some(creation);
        self.peer_dynamic_host = Some(pending.host);
        self.continue_acceptor_after_name(name, creation, true)
    }

    // -------------------------------------------------------------------------
    // Internal helpers
    // -------------------------------------------------------------------------

    /// Internal constructor that accepts an explicit challenge value.
    /// Used by `initiate` (random) and the test constructor (deterministic).
    fn initiate_with_challenge(
        mut local: HandshakeIdentity,
        peer_name: NodeName,
        cookie: &str,
        _peer_creation: u32,
        challenge: u32,
        framing: Framing,
    ) -> (Handshake, Vec<u8>) {
        // Dynamic-name (`DFLAG_NAME_ME`) initiation: when the caller requests a
        // dynamic name, OTP's `make_this_flags` / `publish_flag` advertise
        // `NAME_ME` *instead of* `PUBLISHED` (`dist_util.erl:148`), and the
        // `send_name` carries only the host -- the acceptor assigns the full
        // node name (`dist_util.erl:443`, `handshake_we_started`). We mirror
        // both: clear PUBLISHED so the wire flags and the negotiated flags
        // agree, and send `host` rather than `name@host`. The assigned identity
        // is adopted when the `'named:'` status arrives (see `handle_status`).
        let (name_str, send_creation) = if local.dflags.contains(DFlag::NameMe) {
            local.dflags = local.dflags.clear(DFlag::Published);
            // OTP sends Creation = 0 for a dynamic node; the acceptor assigns
            // the real creation in the `named:` status (`dist_util.erl:696`,
            // `dynamic -> 0`). Send 0 regardless of what the caller set.
            (local.node_name.host().to_owned(), 0)
        } else {
            (local.node_name.to_string(), local.creation())
        };
        let send_name_body = encode_send_name_body(local.dflags.bits(), send_creation, &name_str);
        let send_name_bytes = framing.frame(&send_name_body);

        let hs = Handshake {
            role: HandshakeRole::Initiator,
            state: HandshakeState::AwaitingStatus,
            local,
            peer_name: Some(peer_name),
            peer_creation: None,
            peer_flags: None,
            cookie: cookie.to_owned(),
            defer_accept_cookie: false,
            pending_accept_cookie: None,
            challenge_sent: Some(challenge),
            framing,
            buffer: Vec::new(),
            up_pending: false,
            allow_simultaneous: false,
            peer_dynamic_host: None,
            dynamic_peer_pending: None,
            dynamic_name_pending: None,
            pending_resolution: None,
        };
        (hs, send_name_bytes)
    }

    /// Internal constructor that accepts an explicit challenge value.
    fn accept_with_challenge(
        local: HandshakeIdentity,
        cookie: &str,
        challenge: u32,
        framing: Framing,
    ) -> Handshake {
        Handshake {
            role: HandshakeRole::Acceptor,
            state: HandshakeState::AwaitingName,
            local,
            peer_name: None,
            peer_creation: None,
            peer_flags: None,
            cookie: cookie.to_owned(),
            defer_accept_cookie: false,
            pending_accept_cookie: None,
            challenge_sent: Some(challenge),
            framing,
            buffer: Vec::new(),
            up_pending: false,
            allow_simultaneous: false,
            peer_dynamic_host: None,
            dynamic_peer_pending: None,
            dynamic_name_pending: None,
            pending_resolution: None,
        }
    }

    /// Frame `body` bytes with this handshake's configured prefix width.
    ///
    /// All outgoing `WriteBytes` events go through this so every message
    /// uses the transport-correct framing.
    fn framed(&self, body: &[u8]) -> Vec<u8> {
        self.framing.frame(body)
    }

    /// Transition to [`HandshakeState::Failed`] carrying `make()` and emit a
    /// single terminal [`HandshakeEvent::Closed`] whose `ProtocolError` boxes
    /// the same error.
    ///
    /// `make` is invoked twice -- once for the stored state, once for the
    /// boxed `Closed` reason -- because `DistError` is not `Clone`. Both copies
    /// are identical by construction. This is a cold path (handshake failure),
    /// so the second construction is not a concern.
    fn fail_closed(&mut self, make: impl Fn() -> DistError) -> Vec<HandshakeEvent> {
        self.state = HandshakeState::Failed(make());
        vec![HandshakeEvent::Closed {
            reason: CloseReason::ProtocolError(Box::new(make())),
        }]
    }

    fn fail_auth(
        &mut self,
        stage: AuthStage,
        mut diagnostics: Vec<HandshakeEvent>,
    ) -> Vec<HandshakeEvent> {
        self.state = HandshakeState::Failed(DistError::BadCookieDigest);
        diagnostics.push(HandshakeEvent::AuthFailed { stage });
        diagnostics.push(HandshakeEvent::Closed {
            reason: CloseReason::ProtocolError(Box::new(DistError::BadCookieDigest)),
        });
        diagnostics
    }

    /// Compute the negotiated flags (local AND peer) with
    /// `expand_mandatory_25_flag` normalisation applied to both operands.
    ///
    /// Mirrors `dist_util.erl:expand_mandatory_25_flag/1` (OTP source):
    /// if `DFLAG_MANDATORY_25_DIGEST` is set on a word, it is a shorthand
    /// for all of the flags that were individually mandatory in OTP 25
    /// (`MANDATORY_DFLAGS_25` in `dist.hrl`). Both the local and the peer
    /// word are expanded before the intersection so that either
    /// representation produces the same negotiated outcome.
    ///
    /// Expansion set per `dist.hrl` (values verbatim from
    /// `erts/emulator/beam/dist.h`):
    ///
    /// | Flag                     | Bit        |
    /// |--------------------------|------------|
    /// | DFLAG_EXTENDED_REFERENCES | 0x04      |
    /// | DFLAG_FUN_TAGS           | 0x10       |
    /// | DFLAG_EXTENDED_PIDS_PORTS | 0x100     |
    /// | DFLAG_NEW_FUN_TAGS       | 0x80       |
    /// | DFLAG_EXPORT_PTR_TAG     | 0x200      |
    /// | DFLAG_BIT_BINARIES       | 0x400      |
    /// | DFLAG_NEW_FLOATS         | 0x800      |
    /// | DFLAG_UTF8_ATOMS         | 0x10000    |
    /// | DFLAG_MAP_TAG            | 0x20000    |
    /// | DFLAG_BIG_CREATION       | 0x40000    |
    /// | DFLAG_HANDSHAKE_23       | 0x1000000  |
    fn negotiated_flags(&self) -> DFlags {
        let local_bits = expand_mandatory_25_flag(self.local.dflags.bits());
        let raw_peer_bits = self.peer_flags.map(|f| f.bits()).unwrap_or(0);
        let peer_bits = expand_mandatory_25_flag(raw_peer_bits);
        DFlags::from_bits(local_bits & peer_bits)
    }

    /// Process a single parsed frame body (tag already stripped).
    ///
    /// Returns the events produced by this frame. Transitions state
    /// internally.
    fn process_frame(&mut self, tag: u8, body: &[u8]) -> Vec<HandshakeEvent> {
        match &self.state {
            HandshakeState::AwaitingStatus => self.handle_status(tag, body),
            HandshakeState::AwaitingChallenge => self.handle_recv_challenge(tag, body),
            HandshakeState::AwaitingChallengeAck => self.handle_challenge_ack(tag, body),
            HandshakeState::AwaitingName => self.handle_recv_name(tag, body),
            HandshakeState::AwaitingChallengeReply => self.handle_challenge_reply(tag, body),
            HandshakeState::AwaitingAliveDecision
            | HandshakeState::AwaitingDynamicNameDecision
            | HandshakeState::AwaitingDynamicNameAssignment
            | HandshakeState::AwaitingCookieSelection
            | HandshakeState::AwaitingPendingResolution
            | HandshakeState::AwaitingAliveReply
            | HandshakeState::Complete
            | HandshakeState::Failed(_) => {
                // Paused, awaiting-alive-reply (handled inline), or terminal;
                // feed_bytes breaks before reaching here.
                unreachable!("process_frame called on paused, alive-reply, or terminal state")
            }
        }
    }

    // ---- Initiator path handlers ----

    /// Handle `recv_status`: tag `'s'`, body is the status string bytes.
    ///
    /// Reference: `dist_util.erl` `recv_status/1` ~line 1033.
    fn handle_status(&mut self, tag: u8, body: &[u8]) -> Vec<HandshakeEvent> {
        if tag != TAG_STATUS {
            return self.fail_closed(|| DistError::BadHandshakeMessage {
                tag,
                expected: &[TAG_STATUS],
            });
        }

        // OTP dist_util.erl:1052-1063 guards each status arm with `{_, dynamic}`
        // matching.  A dynamic-name initiator (DFLAG_NAME_ME) is only allowed to
        // receive `not_allowed` or a `named:` status -- any other status means the
        // acceptor did not understand the dynamic-name request, which is a protocol
        // violation: the acceptor should reject with `not_allowed` if it cannot
        // assign a name. We mirror the guard before dispatching into the per-status
        // arms so the arms themselves do not have to repeat the check.
        let is_dynamic_initiator = self.local.dflags.contains(DFlag::NameMe);

        match body {
            b"ok" | b"ok_simultaneous" | b"nok" | b"alive" if is_dynamic_initiator => {
                // Dynamic initiator received a non-named: / non-not_allowed status.
                // Fail closed with a typed error.
                let stat = body.to_vec();
                self.fail_closed(move || DistError::DynamicStatusUnexpected { stat: stat.clone() })
            }
            b"ok" | b"ok_simultaneous" => {
                self.state = HandshakeState::AwaitingChallenge;
                vec![]
            }
            b"nok" => {
                // Acceptor rejected with nok: conflicting pending connection.
                // Reference: dist_util.erl ~1050-1053, {recv_status_failed, nok}.
                self.fail_closed(|| DistError::PeerStatusNok)
            }
            b"not_allowed" => {
                // Acceptor rejected with not_allowed: initiator lacks mandatory flags
                // or is denied by policy.
                // Reference: dist_util.erl ~1055-1057, {recv_status_failed, not_allowed}.
                self.fail_closed(|| DistError::PeerStatusNotAllowed)
            }
            b"alive" => {
                // The acceptor reports that a connection from this node is already
                // active and asks whether to replace it.  Per dist_util.erl
                // `recv_status` ~1070: the initiator replies "true" to claim/replace
                // or "false" to abort.  We pause here and let the caller decide
                // via `resolve_alive`.
                let peer_name = self
                    .peer_name
                    .clone()
                    .expect("initiator always knows peer_name");
                self.state = HandshakeState::AwaitingAliveDecision;
                vec![HandshakeEvent::StatusAlive { peer: peer_name }]
            }
            rest if rest.starts_with(b"named:") => {
                // Dynamic name assignment: the acceptor assigned us a node name
                // in response to our `DFLAG_NAME_ME` request. OTP's `recv_status`
                // first asserts `dynamic = name_type(MyFlgs)` (`dist_util.erl:1046`)
                // -- a `named:` status when we did not request a dynamic name is a
                // protocol violation. Mirror that guard.
                if !self.local.dflags.contains(DFlag::NameMe) {
                    return self.fail_closed(|| DistError::BadFraming {
                        reason: "received named: status but DFLAG_NAME_ME was not requested",
                    });
                }
                // Body after "named:" is: NameLen:16, Name:NameLen, Creation:32
                let named_body = &rest[6..]; // strip "named:"
                if named_body.len() < 2 {
                    return self.fail_closed(|| DistError::BadFraming {
                        reason: "named: status too short for NameLen",
                    });
                }
                let name_len = u16::from_be_bytes([named_body[0], named_body[1]]) as usize;
                if named_body.len() < 2 + name_len + 4 {
                    return self.fail_closed(|| DistError::BadFraming {
                        reason: "named: status too short for name + creation",
                    });
                }
                let name_bytes = &named_body[2..2 + name_len];
                let creation_bytes = &named_body[2 + name_len..2 + name_len + 4];
                let creation = u32::from_be_bytes([
                    creation_bytes[0],
                    creation_bytes[1],
                    creation_bytes[2],
                    creation_bytes[3],
                ]);
                match std::str::from_utf8(name_bytes)
                    .ok()
                    .and_then(|s| NodeName::parse(s).ok())
                {
                    Some(name) => {
                        // OTP asserts the assigned name's host matches the host
                        // we sent (`Host = HSData#hs_data.this_node`,
                        // `dist_util.erl:1048`): the acceptor only fills in the
                        // name part. A mismatch means the acceptor rewrote our
                        // host -- a protocol violation, not a name we adopt.
                        if name.host() != self.local.node_name.host() {
                            return self.fail_closed(|| DistError::BadFraming {
                                reason: "named: assigned name's host does not match the host sent",
                            });
                        }
                        self.dynamic_name_pending = Some(DynamicNamePending {
                            name: name.clone(),
                            creation,
                        });
                        self.state = HandshakeState::AwaitingDynamicNameDecision;
                        vec![HandshakeEvent::DynamicNameProposed { name, creation }]
                    }
                    None => self.fail_closed(|| DistError::BadFraming {
                        reason: "named: status contained invalid node name",
                    }),
                }
            }
            other => {
                // Unrecognised status body; raw ASCII bytes, not an ETF term.
                let bytes = other.to_vec();
                let err = DistError::UnknownStatus {
                    bytes: bytes.clone(),
                };
                self.state = HandshakeState::Failed(DistError::UnknownStatus {
                    bytes: bytes.clone(),
                });
                vec![
                    HandshakeEvent::EarlyStatus { status: bytes },
                    HandshakeEvent::Closed {
                        reason: CloseReason::ProtocolError(Box::new(err)),
                    },
                ]
            }
        }
    }

    /// Handle `recv_challenge`: tag `'N'`, body contains flags/challenge/creation/name.
    ///
    /// Wire shape (body after tag stripped):
    ///   Flags:u64, Challenge:u32, Creation:u32, NameLen:u16, Name:NameLen
    ///
    /// Reference: `dist_util.erl` `recv_challenge_new/2` ~line 932.
    fn handle_recv_challenge(&mut self, tag: u8, body: &[u8]) -> Vec<HandshakeEvent> {
        if tag != TAG_SEND_CHALLENGE {
            return self.fail_closed(|| DistError::BadHandshakeMessage {
                tag,
                expected: &[TAG_SEND_CHALLENGE],
            });
        }

        // body = Flags:8bytes + Challenge:4bytes + Creation:4bytes + NameLen:2bytes + Name
        if body.len() < 18 {
            let got = body.len();
            return self.fail_closed(|| DistError::Truncated { needed: 18, got });
        }

        let flags = u64::from_be_bytes(body[0..8].try_into().expect("slice is 8 bytes"));
        let challenge = u32::from_be_bytes(body[8..12].try_into().expect("slice is 4 bytes"));
        let creation = u32::from_be_bytes(body[12..16].try_into().expect("slice is 4 bytes"));
        let name_len =
            u16::from_be_bytes(body[16..18].try_into().expect("slice is 2 bytes")) as usize;

        if body.len() < 18 + name_len {
            let needed = 18 + name_len;
            let got = body.len();
            return self.fail_closed(|| DistError::Truncated { needed, got });
        }

        let name_bytes = &body[18..18 + name_len];
        let peer_flags = DFlags::from_bits(flags);

        // Validate mandatory flags (peer MUST set the full DFLAG_DIST_MANDATORY
        // set; missing is fatal). Checked after expansion of the OTP-25 digest.
        let mut events = Vec::new();
        if let Some(missing) = missing_mandatory_flags(peer_flags) {
            events.extend(mandatory_failure_events(missing, peer_flags));
            self.state = HandshakeState::Failed(DistError::MandatoryFlagsMissing { missing });
            return events;
        }

        // Validate peer name matches what we expected. The text is borrowed
        // for comparison; the owned allocation happens only when a mismatch
        // needs it for the diagnostic.
        let peer_name_str = match std::str::from_utf8(name_bytes) {
            Ok(s) => s,
            Err(_) => {
                events.extend(self.fail_closed(|| DistError::BadFraming {
                    reason: "peer name in recv_challenge is not valid UTF-8",
                }));
                return events;
            }
        };

        // Initiator knows who it connected to; verify name matches.
        if let Some(expected) = self
            .peer_name
            .as_ref()
            .filter(|expected| expected.as_str() != peer_name_str)
            .cloned()
        {
            let got = peer_name_str.to_owned();
            events.extend(self.fail_closed(|| DistError::NameMismatch {
                expected: expected.clone(),
                got: got.clone(),
            }));
            return events;
        }

        // Store peer info.
        self.peer_flags = Some(peer_flags);
        self.peer_creation = Some(creation);

        // Compute and send challenge reply.
        // Digest = MD5(Latin-1(cookie) ++ peer_challenge_as_decimal_string)
        let digest = match gen_digest(&self.cookie, challenge) {
            Ok(d) => d,
            Err(_) => {
                return self.fail_auth(
                    AuthStage::ChallengeReply,
                    vec![HandshakeEvent::CookieEncodingError {
                        stage: AuthStage::ChallengeReply,
                    }],
                );
            }
        };
        let our_challenge = self
            .challenge_sent
            .expect("challenge_sent always set on initiator");
        let reply_bytes = self.framed(&encode_send_challenge_reply_body(our_challenge, &digest));

        self.state = HandshakeState::AwaitingChallengeAck;
        events.push(HandshakeEvent::WriteBytes(reply_bytes));
        events
    }

    /// Handle `recv_challenge_ack`: tag `'a'`, body is 16-byte digest.
    ///
    /// Reference: `dist_util.erl` `recv_challenge_ack/3` ~line 1011.
    fn handle_challenge_ack(&mut self, tag: u8, body: &[u8]) -> Vec<HandshakeEvent> {
        if tag != TAG_CHALLENGE_ACK {
            return self.fail_closed(|| DistError::BadHandshakeMessage {
                tag,
                expected: &[TAG_CHALLENGE_ACK],
            });
        }

        if body.len() != 16 {
            let got = body.len();
            return self.fail_closed(|| DistError::BadHandshakeBodyLength {
                tag,
                expected: 16,
                got,
            });
        }

        let received_digest: [u8; 16] = body[..16].try_into().expect("slice is 16 bytes");
        let our_challenge = self
            .challenge_sent
            .expect("challenge_sent always set on initiator");
        let expected_digest = match gen_digest(&self.cookie, our_challenge) {
            Ok(d) => d,
            Err(_) => {
                return self.fail_auth(
                    AuthStage::ChallengeAck,
                    vec![HandshakeEvent::CookieEncodingError {
                        stage: AuthStage::ChallengeAck,
                    }],
                );
            }
        };

        if received_digest != expected_digest {
            return self.fail_auth(AuthStage::ChallengeAck, Vec::new());
        }

        // Success.
        let peer_name = self
            .peer_name
            .clone()
            .expect("initiator always knows peer_name");
        let peer_creation = self.peer_creation.expect("filled during recv_challenge");
        let negotiated_flags = self.negotiated_flags();

        self.state = HandshakeState::Complete;
        vec![HandshakeEvent::HandshakeComplete {
            peer: PeerInfo {
                name: peer_name,
                creation: peer_creation,
            },
            negotiated_flags,
        }]
    }

    // ---- Acceptor path handlers ----

    /// Handle `recv_name`: tag `'N'` (or `'n'` -> reject), body contains
    /// flags/creation/name.
    ///
    /// Wire shape (body after tag stripped):
    ///   Flags:u64, Creation:u32, NameLen:u16, Name:NameLen
    ///
    /// Reference: `dist_util.erl` `recv_name_new/2` ~line 773.
    fn handle_recv_name(&mut self, tag: u8, body: &[u8]) -> Vec<HandshakeEvent> {
        if tag == TAG_LEGACY_SEND_NAME {
            // 'n' packet: OTP 22 or older. Reject.
            // The legacy body starts with version bytes; try to parse them.
            let peer_version = if body.len() >= 2 {
                Some(u16::from_be_bytes([body[0], body[1]]))
            } else {
                None
            };
            self.state = HandshakeState::Failed(DistError::BadHandshakeMessage {
                tag: TAG_LEGACY_SEND_NAME,
                expected: &[TAG_SEND_NAME],
            });
            // Emit the diagnostic event first (carries peer version info), then
            // the terminal Closed so adapters relying on Closed for tear-down
            // receive their signal. All other rejection paths use fail_closed
            // which always emits Closed; this path was the lone exception.
            // DistError is not Clone, so we construct two identical copies
            // (tag: u8 and expected: &'static [u8] are both Copy).
            return vec![
                HandshakeEvent::UnsupportedVersion {
                    peer_supports: peer_version,
                },
                HandshakeEvent::Closed {
                    reason: CloseReason::ProtocolError(Box::new(DistError::BadHandshakeMessage {
                        tag: TAG_LEGACY_SEND_NAME,
                        expected: &[TAG_SEND_NAME],
                    })),
                },
            ];
        }

        if tag != TAG_SEND_NAME {
            return self.fail_closed(|| DistError::BadHandshakeMessage {
                tag,
                expected: &[TAG_SEND_NAME],
            });
        }

        let SendNameFields {
            flags: peer_flags,
            creation,
            name: name_bytes,
        } = match decode_send_name_fields(body) {
            Ok(fields) => fields,
            Err((needed, got)) => {
                return self.fail_closed(|| DistError::Truncated { needed, got });
            }
        };

        // Validate mandatory flags (peer MUST set the full DFLAG_DIST_MANDATORY
        // set; missing is fatal). Checked after expansion of the OTP-25 digest.
        let mut events = Vec::new();
        if let Some(missing) = missing_mandatory_flags(peer_flags) {
            // OTP dist_util.erl ~282-294: when the initiator started the
            // connection (OtherStarted=true, which is always true on the
            // acceptor path) and mandatory flags are missing, the acceptor
            // sends `not_allowed` before shutting down.  This gives the
            // initiator a clean typed rejection instead of an unexpected EOF.
            let not_allowed_bytes = self.framed(&encode_send_status_body(b"not_allowed"));
            events.push(HandshakeEvent::WriteBytes(not_allowed_bytes));
            // The diagnostic events follow the wire message in the sequence.
            events.extend(mandatory_failure_events(missing, peer_flags));
            self.state = HandshakeState::Failed(DistError::MandatoryFlagsMissing { missing });
            return events;
        }

        let peer_name_str = match std::str::from_utf8(name_bytes) {
            Ok(s) => s.to_owned(),
            Err(_) => {
                events.extend(self.fail_closed(|| DistError::BadFraming {
                    reason: "peer name in send_name is not valid UTF-8",
                }));
                return events;
            }
        };

        if peer_flags.contains(DFlag::NameMe) {
            if peer_name_str.is_empty() || peer_name_str.contains('@') {
                events.extend(self.fail_closed(|| DistError::BadFraming {
                    reason: "dynamic peer sent an invalid host string",
                }));
                return events;
            }
            self.peer_flags = Some(peer_flags);
            self.peer_creation = Some(creation);
            self.peer_dynamic_host = Some(peer_name_str.clone());
            self.dynamic_peer_pending = Some(DynamicPeerPending {
                host: peer_name_str.clone(),
            });
            self.state = HandshakeState::AwaitingDynamicNameAssignment;
            events.push(HandshakeEvent::DynamicPeerName {
                host: peer_name_str,
                creation,
                peer_flags,
            });
            return events;
        }

        let peer_node = match NodeName::parse(&peer_name_str) {
            Ok(n) => n,
            Err(_) => {
                events.extend(self.fail_closed(|| DistError::BadFraming {
                    reason: "peer name in send_name is not a valid node name",
                }));
                return events;
            }
        };

        self.peer_name = Some(peer_node.clone());
        self.peer_flags = Some(peer_flags);
        self.peer_creation = Some(creation);
        events.extend(self.continue_acceptor_after_name(peer_node, creation, false));
        events
    }

    fn continue_acceptor_after_name(
        &mut self,
        peer_node: NodeName,
        creation: u32,
        dynamic_peer: bool,
    ) -> Vec<HandshakeEvent> {
        let mut events = Vec::new();
        // A dynamic peer routes through name assignment, not the alive
        // exchange: retire the inapplicable marker here so completion
        // cannot request retirement of an old connection without this
        // handshake having passed the matching simultaneous-connect
        // transition.
        self.up_pending &= !dynamic_peer;
        if self.up_pending {
            // Simultaneous-connect / up_pending path (dist_util.erl do_alive/1
            // ~line 385-388): send "alive" to ask the initiator whether to
            // proceed, then wait for its reply in AwaitingAliveReply.
            let alive_bytes = self.framed(&encode_send_status_body(b"alive"));
            self.state = HandshakeState::AwaitingAliveReply;
            events.push(HandshakeEvent::WriteBytes(alive_bytes));
            events.push(HandshakeEvent::AcceptorUpPending {
                peer: PeerInfo {
                    name: peer_node,
                    creation,
                },
            });
            return events;
        }

        if self.defer_accept_cookie {
            return self.pause_accept_cookie(PendingAcceptCookie::Name { dynamic_peer });
        }
        self.finish_acceptor_after_cookie(dynamic_peer)
    }

    fn finish_acceptor_after_cookie(&mut self, dynamic_peer: bool) -> Vec<HandshakeEvent> {
        let peer_node = self.peer_name.as_ref().expect("validated acceptor peer");
        let creation = self.peer_creation.expect("validated acceptor creation");
        let status_body = if dynamic_peer {
            encode_send_named_status_body(peer_node, creation)
        } else if self.allow_simultaneous {
            encode_send_status_body(b"ok_simultaneous")
        } else {
            encode_send_status_body(b"ok")
        };
        let status_bytes = self.framed(&status_body);
        vec![
            HandshakeEvent::WriteBytes(status_bytes),
            self.acceptor_challenge_event(),
        ]
    }

    fn acceptor_challenge_event(&mut self) -> HandshakeEvent {
        let our_challenge = self
            .challenge_sent
            .expect("challenge_sent set in accept_with_challenge");
        let body = encode_send_challenge_body(
            self.local.dflags.bits(),
            our_challenge,
            self.local.creation(),
            self.local.node_name.as_str(),
        );
        let bytes = self.framed(&body);
        self.state = HandshakeState::AwaitingChallengeReply;
        HandshakeEvent::WriteBytes(bytes)
    }

    fn pause_accept_cookie(&mut self, pending: PendingAcceptCookie) -> Vec<HandshakeEvent> {
        self.defer_accept_cookie = false;
        self.pending_accept_cookie = Some(pending);
        self.state = HandshakeState::AwaitingCookieSelection;
        vec![HandshakeEvent::CookieSelection {
            peer: self
                .peer_name
                .as_ref()
                .expect("validated acceptor peer")
                .clone(),
        }]
    }

    /// Handle `recv_challenge_reply`: tag `'r'`, body is Challenge:4 + Digest:16.
    ///
    /// Reference: `dist_util.erl` `recv_challenge_reply/3` ~line 987.
    fn handle_challenge_reply(&mut self, tag: u8, body: &[u8]) -> Vec<HandshakeEvent> {
        if tag != TAG_CHALLENGE_REPLY {
            return self.fail_closed(|| DistError::BadHandshakeMessage {
                tag,
                expected: &[TAG_CHALLENGE_REPLY],
            });
        }

        // body = Challenge:4bytes + Digest:16bytes
        if body.len() != 20 {
            let got = body.len();
            return self.fail_closed(|| DistError::BadHandshakeBodyLength {
                tag,
                expected: 20,
                got,
            });
        }

        let peer_challenge = u32::from_be_bytes(body[0..4].try_into().expect("slice is 4 bytes"));
        let received_digest: [u8; 16] = body[4..20].try_into().expect("slice is 16 bytes");

        // Validate the digest: MD5(Latin-1(cookie) ++ our_challenge_as_decimal)
        let our_challenge = self.challenge_sent.expect("challenge_sent set in accept");
        let expected_digest = match gen_digest(&self.cookie, our_challenge) {
            Ok(d) => d,
            Err(_) => {
                return self.fail_auth(
                    AuthStage::ChallengeReply,
                    vec![HandshakeEvent::CookieEncodingError {
                        stage: AuthStage::ChallengeReply,
                    }],
                );
            }
        };

        if received_digest != expected_digest {
            return self.fail_auth(
                AuthStage::ChallengeReply,
                vec![HandshakeEvent::ChallengeReplyMismatch],
            );
        }

        // Valid. Send challenge_ack: MD5(Latin-1(cookie) ++ peer_challenge_as_decimal)
        let ack_digest = match gen_digest(&self.cookie, peer_challenge) {
            Ok(d) => d,
            Err(_) => {
                return self.fail_auth(
                    AuthStage::ChallengeAck,
                    vec![HandshakeEvent::CookieEncodingError {
                        stage: AuthStage::ChallengeAck,
                    }],
                );
            }
        };
        let ack_bytes = self.framed(&encode_send_challenge_ack_body(&ack_digest));

        let peer_name = self.peer_name.clone().expect("filled during recv_name");
        let peer_creation = self.peer_creation.expect("filled during recv_name");
        let negotiated_flags = self.negotiated_flags();

        if self.up_pending {
            // OTP's dist_util.erl:237-240: when accepted_pending == up_pending,
            // call wait_pending/1 before send_challenge_ack. wait_pending/1
            // (~line 371-381) sends {wait_pending, Node} to the kernel and blocks
            // on {Kernel, pending} until the old connection is dead. In the sans-io
            // model, we stash the ack and peer info, transition to the
            // AwaitingPendingResolution pause, and emit WaitPending so the caller
            // can drive the coordination before calling resolve_pending().
            let peer = PeerInfo {
                name: peer_name.clone(),
                creation: peer_creation,
            };
            self.pending_resolution = Some(PendingResolution {
                ack_bytes,
                peer,
                negotiated_flags,
            });
            self.state = HandshakeState::AwaitingPendingResolution;
            vec![HandshakeEvent::WaitPending { peer_name }]
        } else {
            self.state = HandshakeState::Complete;
            vec![
                HandshakeEvent::WriteBytes(ack_bytes),
                HandshakeEvent::HandshakeComplete {
                    peer: PeerInfo {
                        name: peer_name,
                        creation: peer_creation,
                    },
                    negotiated_flags,
                },
            ]
        }
    }

    /// Handle the initiator's reply to the acceptor's `"alive"` status in the
    /// up_pending simultaneous-connect path.
    ///
    /// Called from `feed_bytes` when in [`HandshakeState::AwaitingAliveReply`].
    /// The entire framed body (length prefix already stripped by the caller) is
    /// `body`.
    ///
    /// Wire shape: `[s][ReplyBytes]` where `ReplyBytes` is `"true"` or `"false"`.
    ///
    /// Reference: `dist_util.erl` `recv_status_reply/1` ~line 1092-1110.
    fn handle_alive_reply(&mut self, body: &[u8]) -> Vec<HandshakeEvent> {
        // The frame body still has the tag byte at index 0.
        if body.is_empty() || body[0] != TAG_STATUS {
            let got = body.to_vec();
            return self.fail_closed(|| DistError::BadAliveReply { got: got.clone() });
        }
        let reply = &body[1..]; // strip 's' tag

        match reply {
            b"true" => {
                // Initiator accepted: continue with send_challenge.
                // Reference: dist_util.erl do_alive/1 ~388: `true -> true`
                // -> handshake resumes from send_challenge.
                if self.defer_accept_cookie {
                    return self.pause_accept_cookie(PendingAcceptCookie::Alive);
                }
                vec![self.acceptor_challenge_event()]
            }
            b"false" => {
                // Initiator declined: abort.
                // Reference: dist_util.erl do_alive/1 ~388: `false -> ?shutdown(Node)`.
                self.fail_closed(|| DistError::PeerAbortedAlive)
            }
            other => {
                let got = other.to_vec();
                self.fail_closed(|| DistError::BadAliveReply { got: got.clone() })
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Wire-format helpers (private)
// ---------------------------------------------------------------------------

/// Encode the body of a `send_name` frame (initiator -> acceptor).
///
/// Returns the body bytes without any length prefix. The caller applies
/// the transport-appropriate framing via [`Framing::frame`].
///
/// Body shape: `[N][Flags:u64][Creation:u32][NameLen:u16][Name]`
///
/// Reference: `dist_util.erl` `send_name/1` ~line 692.
fn encode_send_name_body(flags: u64, creation: u32, name: &str) -> Vec<u8> {
    let name_bytes = name.as_bytes();
    let name_len = name_bytes.len() as u16;
    let mut buf = Vec::with_capacity(1 + 8 + 4 + 2 + name_bytes.len());
    buf.push(TAG_SEND_NAME);
    buf.extend_from_slice(&flags.to_be_bytes());
    buf.extend_from_slice(&creation.to_be_bytes());
    buf.extend_from_slice(&name_len.to_be_bytes());
    buf.extend_from_slice(name_bytes);
    buf
}

/// Encode the body of a `send_status` frame (acceptor -> initiator).
///
/// Returns the body bytes without any length prefix.
///
/// Body shape: `[s][StatusBytes]`
///
/// Reference: `dist_util.erl` `send_status/2` ~line 1113.
fn encode_send_status_body(status: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(1 + status.len());
    buf.push(TAG_STATUS);
    buf.extend_from_slice(status);
    buf
}

/// Encode a dynamic-name status body.
///
/// Body shape: `[s]["named:"][NameLen:u16][Name][Creation:u32]`.
///
/// Reference: `dist_util.erl` `send_status(_, named)` ~line 1113.
fn encode_send_named_status_body(name: &NodeName, creation: u32) -> Vec<u8> {
    let name_bytes = name.as_str().as_bytes();
    let name_len = name_bytes.len() as u16;
    let mut buf = Vec::with_capacity(1 + 6 + 2 + name_bytes.len() + 4);
    buf.push(TAG_STATUS);
    buf.extend_from_slice(b"named:");
    buf.extend_from_slice(&name_len.to_be_bytes());
    buf.extend_from_slice(name_bytes);
    buf.extend_from_slice(&creation.to_be_bytes());
    buf
}

/// Encode the body of a `send_challenge` frame (acceptor -> initiator).
///
/// Returns the body bytes without any length prefix.
///
/// Body shape: `[N][Flags:u64][Challenge:u32][Creation:u32][NameLen:u16][Name]`
///
/// NOTE: Challenge comes BEFORE Creation here, unlike `send_name`.
///
/// Reference: `dist_util.erl` `send_challenge/2` ~line 711.
fn encode_send_challenge_body(flags: u64, challenge: u32, creation: u32, name: &str) -> Vec<u8> {
    let name_bytes = name.as_bytes();
    let name_len = name_bytes.len() as u16;
    let mut buf = Vec::with_capacity(1 + 8 + 4 + 4 + 2 + name_bytes.len());
    buf.push(TAG_SEND_CHALLENGE);
    buf.extend_from_slice(&flags.to_be_bytes());
    buf.extend_from_slice(&challenge.to_be_bytes());
    buf.extend_from_slice(&creation.to_be_bytes());
    buf.extend_from_slice(&name_len.to_be_bytes());
    buf.extend_from_slice(name_bytes);
    buf
}

/// Encode the body of a `send_challenge_reply` frame (initiator -> acceptor).
///
/// Returns the body bytes without any length prefix.
///
/// Body shape: `[r][Challenge:u32][Digest:16]`
///
/// Reference: `dist_util.erl` `send_challenge_reply/3` ~line 725.
fn encode_send_challenge_reply_body(challenge: u32, digest: &[u8; 16]) -> Vec<u8> {
    // tag(1) + challenge(4) + digest(16) = 21
    let mut buf = Vec::with_capacity(21);
    buf.push(TAG_CHALLENGE_REPLY);
    buf.extend_from_slice(&challenge.to_be_bytes());
    buf.extend_from_slice(digest);
    buf
}

/// Encode the body of a `send_challenge_ack` frame (acceptor -> initiator).
///
/// Returns the body bytes without any length prefix.
///
/// Body shape: `[a][Digest:16]`
///
/// Reference: `dist_util.erl` `send_challenge_ack/2` ~line 731.
fn encode_send_challenge_ack_body(digest: &[u8; 16]) -> Vec<u8> {
    // tag(1) + digest(16) = 17
    let mut buf = Vec::with_capacity(17);
    buf.push(TAG_CHALLENGE_ACK);
    buf.extend_from_slice(digest);
    buf
}

/// Compute the MD5 cookie digest.
///
/// OTP formula: `erlang:md5([atom_to_list(Cookie)|integer_to_list(Challenge)])`
///
/// `atom_to_list/1` yields a list of Unicode codepoints and `erlang:md5/1`
/// treats each list element as a single byte -- i.e. Latin-1, not UTF-8.
/// The challenge is formatted as its ASCII decimal representation.
///
/// Returns `Err(DistError::BadCookieDigest)` if the cookie contains a
/// codepoint above U+00FF; such a cookie cannot be represented as a
/// single Latin-1 byte and would produce a different digest than OTP.
///
/// Reference: `dist_util.erl` `gen_digest/2` line 546-547.
pub(crate) fn gen_digest(cookie: &str, challenge: u32) -> Result<[u8; 16], DistError> {
    let mut hasher = Md5::new();
    for ch in cookie.chars() {
        let cp = ch as u32;
        if cp > 0xFF {
            return Err(DistError::BadCookieDigest);
        }
        hasher.update([cp as u8]);
    }
    hasher.update(challenge.to_string().as_bytes());
    Ok(hasher.finalize().into())
}

/// Check the peer's advertised flags against OTP's full mandatory set
/// ([`DFLAG_DIST_MANDATORY`]) after expanding the OTP-25 digest shorthand.
///
/// Returns `Some(missing)` -- the set of absent mandatory bits, named and
/// legacy -- if the peer is missing any; `None` if all are present. A peer
/// that sets `DFLAG_MANDATORY_25_DIGEST` is treated as asserting the whole
/// OTP-25 mandatory set even if the individual bits are absent
/// (`expand_mandatory_25_flag`), matching OTP's negotiation.
fn missing_mandatory_flags(peer_flags: DFlags) -> Option<DFlags> {
    let expanded = expand_mandatory_25_flag(peer_flags.bits());
    let missing = DFLAG_DIST_MANDATORY & !expanded;
    (missing != 0).then(|| DFlags::from_bits(missing))
}

/// Build the events for a mandatory-flag rejection: a per-flag
/// [`HandshakeEvent::MissingMandatoryFlag`] for each *named* missing flag, then
/// a [`HandshakeEvent::FlagNegotiationFailed`] diagnostic when a named flag is
/// among the missing, and in every case the canonical terminal
/// [`HandshakeEvent::Closed`] carrying `DistError::MandatoryFlagsMissing` with
/// the FULL missing mask (named and unnamed bits together), so adapters can
/// report the complete set without accumulating the per-flag events.
fn mandatory_failure_events(missing: DFlags, peer_offered: DFlags) -> Vec<HandshakeEvent> {
    let mut events = Vec::new();
    let mut first_named = None;
    for &flag in NAMED_MANDATORY_FLAGS {
        if missing.contains(flag) {
            events.push(HandshakeEvent::MissingMandatoryFlag { flag });
            if first_named.is_none() {
                first_named = Some(flag);
            }
        }
    }
    if let Some(flag) = first_named {
        events.push(HandshakeEvent::FlagNegotiationFailed {
            missing: flag,
            peer_offered,
        });
    }
    events.push(HandshakeEvent::Closed {
        reason: CloseReason::ProtocolError(Box::new(DistError::MandatoryFlagsMissing { missing })),
    });
    events
}

/// Expand `DFLAG_MANDATORY_25_DIGEST` shorthand into the full set of flags
/// it represents.
///
/// Mirrors `dist_util.erl:expand_mandatory_25_flag/1`.  When the peer sets
/// `DFLAG_MANDATORY_25_DIGEST` (bit 0x4000000) it is asserting that all of
/// the flags in `?MANDATORY_DFLAGS_25` are also set, even if those individual
/// bits are absent.  OTP applies this to the peer's offer before the
/// `local & peer` intersection (`dist_util.erl:210` and `:457` at OTP-29.1.2);
/// the local flags are not expanded (`:212-213`).
///
/// Expansion set sourced from `dist.hrl:MANDATORY_DFLAGS_25` and verified
/// against `erts/emulator/beam/dist.h:DFLAG_DIST_MANDATORY_25`.
pub fn expand_mandatory_25_flag(flags: u64) -> u64 {
    // DFLAG_MANDATORY_25_DIGEST = 0x4000000
    if flags & 0x0400_0000 != 0 {
        // OR in the OTP-25 mandatory set (see `DFLAG_DIST_MANDATORY_25`).
        flags | DFLAG_DIST_MANDATORY_25
    } else {
        flags
    }
}

/// The fields of a `send_name` body after its tag (`dist_util:recv_name_new/2`).
struct SendNameFields<'a> {
    flags: DFlags,
    creation: u32,
    name: &'a [u8],
}

/// Decodes Flags:u64, Creation:u32, NameLen:u16, Name. A short body fails with
/// the `(needed, got)` byte counts.
fn decode_send_name_fields(fields: &[u8]) -> Result<SendNameFields<'_>, (usize, usize)> {
    let got = fields.len();
    let header: &[u8; 14] = fields
        .get(..14)
        .and_then(|h| h.try_into().ok())
        .ok_or((14, got))?;
    let [f0, f1, f2, f3, f4, f5, f6, f7, c0, c1, c2, c3, n0, n1] = *header;
    let name_len = usize::from(u16::from_be_bytes([n0, n1]));
    let name = fields.get(14..14 + name_len).ok_or((14 + name_len, got))?;
    Ok(SendNameFields {
        flags: DFlags::from_bits(u64::from_be_bytes([f0, f1, f2, f3, f4, f5, f6, f7])),
        creation: u32::from_be_bytes([c0, c1, c2, c3]),
        name,
    })
}

/// The static node name a `send_name` frame body announces, read before the
/// handshake consumes the frame, so an acceptor can arbitrate a simultaneous
/// connect from that peer (`dist_util:mark_pending/1`) before feeding it.
///
/// `body` is the frame without its length prefix: `'N'`, Flags:u64,
/// Creation:u32, NameLen:u16, Name. It is decoded and flag-checked exactly as
/// [`Handshake`] does, so `None` covers every frame the handshake rejects
/// before arbitration (another message, a truncated body, missing mandatory
/// flags, a name that does not parse) as well as a dynamic-name (`NameMe`)
/// request, which announces only a host. OTP likewise checks the flags before
/// it marks the connection pending (`dist_util.erl` `handshake_other_started/1`).
#[must_use]
pub fn send_name_peer(body: &[u8]) -> Option<NodeName> {
    let (&tag, fields) = body.split_first()?;
    if tag != TAG_SEND_NAME {
        return None;
    }
    let fields = decode_send_name_fields(fields).ok()?;
    if missing_mandatory_flags(fields.flags).is_some() || fields.flags.contains(DFlag::NameMe) {
        return None;
    }
    NodeName::parse(std::str::from_utf8(fields.name).ok()?).ok()
}

/// Generate a random u32 challenge value.
///
/// For production use only. Tests use the deterministic constructors below.
///
/// We use `rand::random` (a CSPRNG) rather than OTP's deterministic mix of
/// `phash2` / `monotonic_time` / `unique_integer` / four `statistics` calls
/// (`dist_util.erl:553-565`). The challenge is opaque to the handshake
/// protocol -- its only role is as input to the MD5 digest, and any 32-bit
/// value works. The CSPRNG gives stronger entropy with the same observable
/// shape; OTP's mixing function exists because OTP did not have a CSPRNG
/// on the bootstrap path. Same rationale as `erly-cookie::gen_cookie_string`.
pub fn gen_challenge() -> u32 {
    rand::random()
}

// ---------------------------------------------------------------------------
// Test-only constructors (deterministic challenge for reproducible tests)
// ---------------------------------------------------------------------------
//
// These are `pub` so integration tests in `tests/` can use them without
// a `cfg(test)` gate (which only applies within the crate). The `doc(hidden)`
// attribute keeps them out of rendered documentation.

impl Handshake {
    /// Initiator constructor with an explicit challenge value.
    ///
    /// Bypasses the random `gen_challenge()` call, making tests deterministic.
    /// Not intended for production use; marked `#[doc(hidden)]` to signal
    /// test-only intent.
    ///
    /// Uses [`Framing::Packet2`] (plaintext dist). Call
    /// [`Handshake::initiate`] directly if you need a different framing.
    #[doc(hidden)]
    pub fn with_initiate_challenge(
        local: HandshakeIdentity,
        peer_name: NodeName,
        cookie: &str,
        peer_creation: u32,
        challenge: u32,
    ) -> (Handshake, Vec<u8>) {
        Self::initiate_with_challenge(
            local,
            peer_name,
            cookie,
            peer_creation,
            challenge,
            Framing::Packet2,
        )
    }

    /// Acceptor constructor with an explicit challenge value.
    ///
    /// Bypasses the random `gen_challenge()` call, making tests deterministic.
    /// Not intended for production use; marked `#[doc(hidden)]` to signal
    /// test-only intent.
    ///
    /// Uses [`Framing::Packet2`] (plaintext dist). Call
    /// [`Handshake::accept`] directly if you need a different framing.
    #[doc(hidden)]
    pub fn with_accept_challenge(
        local: HandshakeIdentity,
        cookie: &str,
        challenge: u32,
    ) -> Handshake {
        Self::accept_with_challenge(local, cookie, challenge, Framing::Packet2)
    }

    /// Acceptor constructor with an explicit challenge value and explicit framing.
    ///
    /// Bypasses the random `gen_challenge()` call, making tests deterministic.
    /// Not intended for production use; marked `#[doc(hidden)]` to signal
    /// test-only intent.
    ///
    /// Use this variant when testing with non-default framing (e.g.
    /// [`Framing::Packet4`] for TLS dist).
    #[doc(hidden)]
    pub fn accept_with_challenge_and_framing(
        local: HandshakeIdentity,
        cookie: &str,
        challenge: u32,
        framing: Framing,
    ) -> Handshake {
        Self::accept_with_challenge(local, cookie, challenge, framing)
    }

    /// Returns the current state.
    ///
    /// Exposed for testing; marked `#[doc(hidden)]`.
    #[doc(hidden)]
    pub fn state(&self) -> &HandshakeState {
        &self.state
    }
}
