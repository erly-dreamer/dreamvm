//! Error types for the Erlang distribution protocol state machine.

use std::fmt;

use erly_symbols::NodeName;

use crate::{DFlag, DFlags};

/// Why a runtime cookie source cannot authenticate a selected peer.
///
/// No cookie material is retained in this error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CookieResolverError {
    /// The selected runtime value is not an authentication cookie.
    InvalidCookie,
    /// The runtime cookie authority cannot serve the lookup.
    Unavailable,
}

impl fmt::Display for CookieResolverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidCookie => "runtime selected an invalid authentication cookie",
            Self::Unavailable => "runtime cookie authority is unavailable",
        })
    }
}

impl std::error::Error for CookieResolverError {}

/// Errors returned by the distribution handshake and connection state
/// machines.
///
/// No `panic!` on user input: every decode failure produces a typed variant
/// rather than crashing the state machine.
#[derive(Debug)]
pub enum DistError {
    /// The runtime cookie authority rejected this handshake before its challenge.
    CookieResolution {
        /// The typed selection failure, without cookie material.
        source: CookieResolverError,
    },
    /// A handshake frame was shorter than the fixed minimum its stage
    /// requires.
    ///
    /// Only the handshake produces this variant, and only fatally: the
    /// handshake fails closed and the close reason carries it as a protocol
    /// error. The post-handshake codec never does: `feed_bytes` retains
    /// partial input silently (no event) until a full frame is available.
    Truncated {
        /// Number of bytes required to complete the frame.
        needed: usize,
        /// Number of bytes actually present in the buffer.
        got: usize,
    },

    /// A frame or its control message broke a framing or protocol shape
    /// invariant.
    ///
    /// Covers bodies shorter than their minimum size (for example a
    /// fragment frame without its 16 bytes of sequence and fragment ids),
    /// fragment sequencing violations, and control
    /// tuples whose fields have the wrong shape. `reason` names the
    /// specific invariant.
    BadFraming {
        /// Human-readable description of the constraint violated.
        reason: &'static str,
    },

    /// The distribution-header tag byte was not one of the recognised
    /// values: `'D'` (68, distribution header) or `'p'` (112, legacy
    /// pass-through).
    ///
    /// Tick frames are a zero-length frame (length prefix == 0) and are
    /// handled before the tag dispatch; they do not carry a tag byte and
    /// never trigger this error.
    ///
    /// `'E'` (69, fragment header) and `'F'` (70, fragment continuation)
    /// are handled by the `DFLAG_FRAGMENTS` path and do not trigger this
    /// error when negotiated or when the frame is for the skip path.
    UnknownTag {
        /// The unrecognised tag byte.
        tag: u8,
    },

    /// A distribution header used a feature this connection did not
    /// negotiate.
    ///
    /// Currently raised when a header carries atom-cache entries although
    /// `DFLAG_DIST_HDR_ATOM_CACHE` was not negotiated. Failures inside a
    /// negotiated atom cache surface as [`DistError::AtomCache`] instead.
    UnsupportedDistributionHeader {
        /// Human-readable description of the unsupported feature.
        reason: &'static str,
    },

    /// An atom-cache encode or decode operation failed.
    ///
    /// Returned when the inbound distribution header references an untaught
    /// cache slot, marks a slot new twice, overflows the 255-entry cap, or
    /// the body contains an `ATOM_CACHE_REF` with an out-of-range index.
    ///
    /// This is a protocol error: the connection transitions to `Failed` and
    /// the adapter must close the socket.  An atom-cache desync is not
    /// recoverable on the same channel.
    AtomCache {
        /// The specific cache failure.
        source: crate::atom_cache::AtomCacheError,
    },

    /// The control tuple's first integer was not a handled opcode.
    ///
    /// Fires for any opcode the state machine does not decode -- values
    /// absent from OTP's `enum dop`, and obsolete ops OTP itself rejects
    /// (the pre-OTP-26 `DOP_UNLINK`, op 4). All of these are fatal: OTP
    /// routes them through `goto invalid_message` ->
    /// `erts_kill_dist_connection`, so erly surfaces them as a fatal
    /// `BadFrame` and the adapter tears the connection down.
    BadOp {
        /// The unrecognised opcode byte.
        op: u8,
    },

    /// The control tuple's arity did not match the expected shape for
    /// its opcode.
    BadControlTupleArity {
        /// The opcode whose arity was checked.
        op: u8,
        /// The arity the opcode requires.
        expected: usize,
        /// The arity present in the decoded tuple.
        got: usize,
    },

    /// A term in a control tuple was the wrong type for the expected
    /// identity kind.
    ///
    /// For example, a `{19, FromPid, ...}` control tuple where element 1
    /// is an `Atom` rather than a `Pid`.
    IdentityKindMismatch {
        /// The identity kind that was expected.
        expected: IdentityKind,
    },

    /// Malformed ETF in a `Term`-shaped field: either a control-tuple
    /// field or a message payload failed to decode.
    EtfDecode {
        /// The underlying decode error from `erly-etf`.
        source: erly_etf::DecodeError,
    },

    /// The MD5 cookie digest failed: either the digest received in
    /// `recv_challenge_reply` or `recv_challenge_ack` did not match the
    /// expected value, or the local digest could not be computed because
    /// the configured cookie is not representable (a codepoint above
    /// U+00FF cannot round-trip through OTP's Latin-1 digest formula).
    ///
    /// Reference: `dist_util.erl`'s `gen_digest` and the
    /// challenge-reply / challenge-ack receive paths.
    BadCookieDigest,

    /// A handshake-stage byte did not match the tag for the expected
    /// stage.
    ///
    /// For example: expected `'s'` for a status message, received
    /// something else.
    BadHandshakeMessage {
        /// The tag byte that was present.
        tag: u8,
        /// The tag bytes the state machine expected at this stage.
        expected: &'static [u8],
    },

    /// A fixed-size handshake message carried the wrong body length.
    ///
    /// OTP requires exact lengths for challenge replies and acknowledgements;
    /// extra bytes are a protocol error rather than ignorable padding.
    BadHandshakeBodyLength {
        /// The handshake message tag whose body was checked.
        tag: u8,
        /// The exact body length required after the tag.
        expected: usize,
        /// The body length received after the tag.
        got: usize,
    },

    /// The peer's `recv_challenge` named a different node from the one
    /// the initiator connected to.
    NameMismatch {
        /// The node name the initiator expected.
        expected: NodeName,
        /// The node name string actually received from the wire.
        got: String,
    },

    /// The peer's capability flag set lacked one or more flags in OTP's
    /// mandatory set (`DFLAG_DIST_MANDATORY` = `DFLAG_DIST_MANDATORY_25` |
    /// `DFLAG_DIST_MANDATORY_26`, `dist.h:96`), checked after
    /// `expand_mandatory_25_flag`.
    MandatoryFlagsMissing {
        /// The full set of missing mandatory flags (named and legacy bits).
        missing: DFlags,
    },

    /// An encoded extent exceeded the 4-byte length-prefix capacity
    /// (`u32::MAX` bytes).
    ///
    /// The direct frame builder returns this when the encoded body exceeds
    /// the prefix capacity. The fragment builder returns it when the
    /// aggregate output arithmetic overflows `usize`: the rounded-up
    /// fragment count (`payload.len().div_ceil(FRAGMENT_SIZE)`) times the
    /// per-frame overhead, plus the payload itself, is checked rather than
    /// assumed to fit. The check is a correctness bound, not a resource
    /// limit.
    FrameTooLarge {
        /// The actual body length that could not be encoded.
        len: usize,
    },

    /// An inbound frame declared a length that exceeds the maximum the
    /// state machine is willing to buffer.
    ///
    /// The cap (`MAX_FRAME_LEN`) protects against runaway allocation on
    /// malformed input. `feed_bytes` first copies the bytes the caller
    /// supplies into its buffer; the cap fires there, as soon as a declared
    /// length prefix becomes visible in that buffer.
    FrameLengthExceedsCap {
        /// The length declared by the peer.
        declared: usize,
        /// The maximum the state machine accepts.
        cap: usize,
    },

    /// The caller attempted to encode a message whose opcode requires a
    /// dflag that was not agreed during the handshake.
    ///
    /// This is a programmer-error guard: the channel stays open, so the
    /// caller can attempt a different message.
    FeatureNotNegotiated {
        /// The dflag that is required but was not negotiated.
        flag: DFlag,
    },

    /// The peer's `recv_status` carried bytes we do not recognise as any
    /// of the known status responses (`ok`, `ok_simultaneous`, `nok`,
    /// `not_allowed`, `alive`, or the `named:` prefix).
    UnknownStatus {
        /// The raw status bytes from the wire (after the `'s'` tag).
        bytes: Vec<u8>,
    },

    /// The acceptor reported `nok`: the connection was rejected because a
    /// conflicting pending connection already exists.
    ///
    /// Maps to OTP `{recv_status_failed, nok}` (dist_util.erl ~1050-1053).
    PeerStatusNok,

    /// The acceptor reported `not_allowed`: the initiator is not permitted to
    /// connect to this node (e.g. missing mandatory flags on the acceptor's
    /// side, or an explicit deny policy).
    ///
    /// Maps to OTP `{recv_status_failed, not_allowed}` (dist_util.erl ~1055-1057).
    PeerStatusNotAllowed,

    /// The acceptor reported `alive` and the initiator replied `false` to
    /// decline the takeover.
    ///
    /// An existing connection to the same node is already up.  The initiator
    /// declined to replace it: `resolve_alive(false)` was called (or the
    /// blocking adapter's `AliveResolution::Decline` knob was in effect).
    ConnectionAliveDeclined,

    /// The caller rejected the dynamic local identity proposed in the
    /// acceptor's `named:` status.
    ///
    /// The protocol has no rejection or retry response at this stage. The
    /// initiator therefore closes without sending a challenge reply.
    DynamicNameRejected {
        /// The proposed local node name.
        name: erly_symbols::NodeName,
        /// The proposed local creation.
        creation: u32,
    },

    /// A handshake frame declared a length exceeding the correctness bound.
    ///
    /// Handshake frames are known-small (send_name, challenge, and digest
    /// frames are all well under a few KiB).  Accepting arbitrarily large
    /// declared lengths would cause unbounded allocation before any bytes
    /// are read from the socket.
    ///
    /// The cap mirrors the post-handshake `MAX_FRAME_LEN` guard in
    /// `Connection` and is a correctness bound, not a resource limit.
    HandshakeFrameTooLarge {
        /// The length declared in the frame's length prefix.
        len: usize,
        /// The maximum the state machine accepts.
        max: usize,
    },

    /// The initiator replied `"false"` to the acceptor's `"alive"` status
    /// in the simultaneous-connect / up_pending path.
    ///
    /// During a simultaneous-connect where the acceptor side enters the
    /// `up_pending` state, the acceptor sends `send_status("alive")` to
    /// ask whether the initiator wants to continue. When the initiator
    /// replies `"false"`, the connection is aborted by the initiator's
    /// choice.
    ///
    /// Reference: `dist_util.erl` `do_alive/1` and `recv_status_reply/1`
    /// ~line 385-388.
    PeerAbortedAlive,

    /// The acceptor received an unexpected body in the `recv_status_reply`
    /// frame during the up_pending exchange.
    ///
    /// The only valid replies are `"true"` and `"false"` per OTP's
    /// `recv_status_reply` (`dist_util.erl` ~1092-1110).
    ///
    /// The retained extent depends on the parse stage: a frame whose first
    /// byte is not the `'s'` status tag carries the complete frame body
    /// (tag included); a recognized tag followed by an unrecognized reply
    /// carries only the bytes after the tag.
    BadAliveReply {
        /// The retained diagnostic bytes for this failure (see above).
        got: Vec<u8>,
    },

    /// An initiator with `DFLAG_NAME_ME` set received a non-`named:` status.
    ///
    /// OTP's `dist_util.erl:1052-1063` guards each status arm with
    /// `{_, dynamic}` matching: a dynamic-name initiator is only allowed to
    /// receive `not_allowed` or a `named:` status. Any other status (including
    /// `ok`, `ok_simultaneous`, `nok`, and `alive`) is a protocol violation when
    /// the initiator has requested a dynamic name, because the acceptor should
    /// have assigned a name via `named:` or rejected with `not_allowed`.
    ///
    /// Reference: `dist_util.erl` `recv_status` `{_, dynamic}` guard ~1052-1063.
    DynamicStatusUnexpected {
        /// The raw status bytes from the wire (after the `'s'` tag).
        stat: Vec<u8>,
    },

    /// The SEND opcode's Unused sentinel field was not `am_Empty` (empty atom).
    ///
    /// OTP's `dist.c:2532-2534` asserts (debug-only) that this position is
    /// `am_Empty` -- the empty atom `''`.  We surface non-`am_Empty` values as
    /// a typed error to catch protocol drift early instead of silently
    /// accepting an unexpected shape.
    ///
    /// Note: REG_SEND (ops 6/16) is explicitly excluded from this validation;
    /// `dist.c:2472` documents that the cookie position is intentionally not
    /// validated there.
    SendUnusedNotEmpty {
        /// The opcode (2 for SEND, 12 for SEND_TT).
        op: u8,
        /// A description of the term that was actually present.
        got: erly_etf::TermDescription,
    },
}

/// Which Erlang identity type was expected at a control-tuple position.
///
/// Used in [`DistError::IdentityKindMismatch`] to identify the field that
/// failed validation.
///
/// `Port` is absent: no v0.1 control message carries a `Port` identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdentityKind {
    /// A `Pid` field.
    Pid,
    /// A `Reference` field.
    Reference,
    /// An `Atom` field (e.g. a registered name in a control tuple).
    Atom,
}

/// Which handshake stage was active when an authentication failure
/// occurred.
///
/// Used in [`HandshakeEvent::AuthFailed`][crate::HandshakeEvent].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuthStage {
    /// The challenge reply (initiator sends a digest of peer's
    /// challenge).
    ChallengeReply,
    /// The challenge ack (acceptor sends a digest of initiator's
    /// challenge).
    ChallengeAck,
}

/// The reason a peer-side connection was closed.
///
/// Used in [`HandshakeEvent::Closed`][crate::HandshakeEvent].
#[derive(Debug)]
pub enum CloseReason {
    /// The peer closed the connection cleanly (EOF on the read side).
    Eof,
    /// The connection closed mid-frame (partial data present).
    Truncated,
    /// The connection closed because a protocol error was detected.
    ProtocolError(Box<DistError>),
}

impl fmt::Display for DistError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CookieResolution { source } => write!(f, "cookie selection failed: {source}"),
            Self::Truncated { needed, got } => {
                write!(f, "frame truncated: needed {needed} bytes, got {got}")
            }
            Self::BadFraming { reason } => {
                write!(f, "bad framing: {reason}")
            }
            Self::UnknownTag { tag } => {
                write!(f, "unknown distribution header tag {tag:#04x}")
            }
            Self::UnsupportedDistributionHeader { reason } => {
                write!(f, "unsupported distribution header: {reason}")
            }
            Self::AtomCache { source } => {
                write!(f, "atom-cache error: {source}")
            }
            Self::BadOp { op } => {
                write!(f, "unknown control-message opcode {op}")
            }
            Self::BadControlTupleArity { op, expected, got } => {
                write!(
                    f,
                    "control tuple for op {op} has arity {got}, expected {expected}"
                )
            }
            Self::EtfDecode { source } => {
                write!(f, "ETF decode error: {source}")
            }
            Self::BadCookieDigest => {
                write!(f, "cookie digest check failed")
            }
            Self::BadHandshakeMessage { tag, expected } => {
                write!(
                    f,
                    "unexpected handshake tag {tag:#04x}; expected one of {expected:?}"
                )
            }
            Self::BadHandshakeBodyLength { tag, expected, got } => {
                write!(
                    f,
                    "handshake message {tag:#04x} has body length {got}, expected {expected}"
                )
            }
            Self::NameMismatch { expected, got } => {
                write!(
                    f,
                    "peer node name mismatch: expected {expected}, got {got:?}"
                )
            }
            Self::MandatoryFlagsMissing { missing } => {
                write!(
                    f,
                    "peer is missing mandatory capability flags (missing bits {:#x})",
                    missing.bits()
                )
            }
            Self::IdentityKindMismatch { expected } => {
                write!(
                    f,
                    "control-tuple term is wrong type; expected a {expected:?}"
                )
            }
            Self::FrameTooLarge { len } => {
                write!(
                    f,
                    "encoded message body ({len} bytes) exceeds u32::MAX length-prefix capacity"
                )
            }
            Self::FrameLengthExceedsCap { declared, cap } => {
                write!(
                    f,
                    "peer declared frame length {declared} bytes; exceeds cap of {cap} bytes"
                )
            }
            Self::FeatureNotNegotiated { flag } => {
                write!(
                    f,
                    "cannot encode message: dflag {flag:?} was not negotiated during the handshake"
                )
            }
            Self::UnknownStatus { bytes } => {
                write!(f, "peer sent unrecognised recv_status bytes: {:?}", bytes)
            }
            Self::PeerStatusNok => {
                write!(f, "acceptor rejected connection with status 'nok'")
            }
            Self::PeerStatusNotAllowed => {
                write!(f, "acceptor rejected connection with status 'not_allowed'")
            }
            Self::ConnectionAliveDeclined => {
                write!(
                    f,
                    "acceptor reported existing connection alive; initiator declined takeover"
                )
            }
            Self::DynamicNameRejected { name, creation } => {
                write!(
                    f,
                    "dynamic local identity {name} with creation {creation} was rejected"
                )
            }
            Self::HandshakeFrameTooLarge { len, max } => {
                write!(
                    f,
                    "handshake frame declared length {len} bytes; \
                     exceeds correctness-bound cap of {max} bytes"
                )
            }
            Self::PeerAbortedAlive => {
                write!(
                    f,
                    "initiator replied 'false' to acceptor's 'alive' status \
                     (up_pending simultaneous-connect path aborted by initiator)"
                )
            }
            Self::BadAliveReply { got } => {
                write!(
                    f,
                    "unexpected reply to 'alive' status in up_pending path: \
                     expected 'true' or 'false', got {:?}",
                    got
                )
            }
            Self::DynamicStatusUnexpected { stat } => {
                write!(
                    f,
                    "dynamic-name initiator (DFLAG_NAME_ME) received unexpected status {:?}; \
                     only 'not_allowed' or 'named:...' are valid for a dynamic initiator",
                    stat
                )
            }
            Self::SendUnusedNotEmpty { op, got } => {
                write!(
                    f,
                    "SEND op {op}: Unused sentinel must be am_Empty (empty atom ''), got {got}"
                )
            }
        }
    }
}

impl std::error::Error for DistError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::CookieResolution { source } => Some(source),
            Self::EtfDecode { source } => Some(source),
            Self::AtomCache { source } => Some(source),
            _ => None,
        }
    }
}

impl fmt::Display for CloseReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Eof => write!(f, "peer closed connection (EOF)"),
            Self::Truncated => write!(f, "peer closed mid-frame (truncated)"),
            Self::ProtocolError(e) => write!(f, "peer closed due to protocol error: {e}"),
        }
    }
}

impl fmt::Display for IdentityKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pid => write!(f, "Pid"),
            Self::Reference => write!(f, "Reference"),
            Self::Atom => write!(f, "Atom"),
        }
    }
}

impl fmt::Display for AuthStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ChallengeReply => write!(f, "challenge_reply"),
            Self::ChallengeAck => write!(f, "challenge_ack"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The digest diagnostic must not claim a mismatch when the configured
    /// cookie cannot be encoded for the local digest.
    #[test]
    fn bad_cookie_digest_display_names_a_check_failure() {
        assert_eq!(
            DistError::BadCookieDigest.to_string(),
            "cookie digest check failed"
        );
    }

    /// The missing-mask diagnostic names the complete set.
    #[test]
    fn mandatory_flags_missing_display_lists_the_bits() {
        let err = DistError::MandatoryFlagsMissing {
            missing: DFlags::from_bits(DFlag::UnlinkId.bits()),
        };
        let s = err.to_string();
        assert!(
            s.contains("missing mandatory capability flags"),
            "display must name the missing set: {s}"
        );
    }
}
