//! Error types for the Erlang distribution protocol state machine.

use std::fmt;

use rizer_symbols::NodeName;

use crate::DFlag;

/// Errors returned by the distribution handshake and connection state
/// machines.
///
/// No `panic!` on user input; no `unwrap` outside tests. Every decode
/// failure produces a typed variant rather than crashing the state
/// machine.
#[derive(Debug)]
pub enum DistError {
    /// The buffer was shorter than the framing required.
    ///
    /// The state machine retains the partial bytes and waits for more;
    /// this variant is informational rather than fatal when returned from
    /// `feed_bytes`.
    Truncated {
        /// Number of bytes required to complete the frame.
        needed: usize,
        /// Number of bytes actually present in the buffer.
        got: usize,
    },

    /// A length-prefixed frame declared a body shorter than the minimum
    /// valid size.
    ///
    /// For example, a post-handshake frame needs at least one byte for
    /// the distribution-header tag plus the ETF version magic.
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
    /// v0.1 rejects `'E'` (69, fragment header) and `'F'` (70, fragment
    /// continuation) since `DFLAG_FRAGMENTS` is out of scope.
    UnknownTag {
        /// The unrecognised tag byte.
        tag: u8,
    },

    /// A `'D'`-tagged distribution header declared atom-cache entries
    /// that cannot be honored.
    ///
    /// `DFLAG_DIST_HDR_ATOM_CACHE` is declared rejected in v0.1; a peer
    /// that sends a header with a non-zero atom-cache count despite our
    /// rejection triggers this error.
    UnsupportedDistributionHeader {
        /// Human-readable description of the unsupported feature.
        reason: &'static str,
    },

    /// The control tuple's first integer was not a recognised opcode.
    ///
    /// Distinct from `DistEvent::UnsupportedOp` (which surfaces *known*
    /// but out-of-scope ops); this fires for values not present in OTP's
    /// `enum dop`.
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

    /// A `Pid`, `Port`, or `Reference` field of a control tuple failed
    /// validation (e.g. `creation == 0`).
    BadIdentity {
        /// Which identity type failed validation.
        kind: IdentityKind,
        /// The underlying construction error from `rizer-symbols`.
        source: rizer_symbols::ConstructionError,
    },

    /// A term in a control tuple was the wrong type for the expected
    /// identity kind.
    ///
    /// For example, a `{19, FromPid, ...}` control tuple where element 1
    /// is an `Atom` rather than a `Pid`.  Distinct from
    /// [`DistError::BadIdentity`], which fires when the term *is* the
    /// right type but its field values are invalid (e.g. `creation == 0`).
    IdentityKindMismatch {
        /// The identity kind that was expected.
        expected: IdentityKind,
    },

    /// A `Term`-shaped field of a control tuple contained malformed ETF.
    EtfDecode {
        /// The underlying decode error from `rizer-etf`.
        source: rizer_etf::DecodeError,
    },

    /// The MD5 digest in `recv_challenge_reply` or `recv_challenge_ack`
    /// did not match the expected value.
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

    /// The peer's `recv_challenge` named a different node from the one
    /// the initiator connected to.
    NameMismatch {
        /// The node name the initiator expected.
        expected: NodeName,
        /// The node name string actually received from the wire.
        got: String,
    },

    /// The peer's capability flag set lacked a flag that v0.1 requires
    /// for the negotiated protocol.
    RequiredFlagMissing {
        /// The missing flag.
        flag: DFlag,
    },

    /// The encoded message body exceeds the 4-byte length-prefix capacity
    /// (`u32::MAX` bytes).
    ///
    /// In practice this cannot occur with well-formed Erlang terms because
    /// the distribution protocol predates 4 GB messages; the check is a
    /// correctness bound, not a resource limit.
    FrameTooLarge {
        /// The actual body length that could not be encoded.
        len: usize,
    },

    /// An inbound frame declared a length that exceeds the maximum the
    /// state machine is willing to buffer.
    ///
    /// The cap (`MAX_FRAME_LEN`) protects against runaway allocation on
    /// malformed input before bytes are read from the socket.
    FrameLengthExceedsCap {
        /// The length declared by the peer.
        declared: usize,
        /// The maximum the state machine accepts.
        cap: usize,
    },
}

/// Which Erlang identity type failed construction.
///
/// Used in [`DistError::BadIdentity`] and [`DistError::IdentityKindMismatch`]
/// to identify the field that caused the error.
///
/// `Port` is absent: no v0.1 control message carries a `Port` identity.
/// Re-added when `SpawnRequest` or similar variants land.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdentityKind {
    /// A `Pid` field.
    Pid,
    /// A `Reference` field.
    Reference,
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
            Self::BadOp { op } => {
                write!(f, "unknown control-message opcode {op}")
            }
            Self::BadControlTupleArity { op, expected, got } => {
                write!(
                    f,
                    "control tuple for op {op} has arity {got}, expected {expected}"
                )
            }
            Self::BadIdentity { kind, source } => {
                write!(f, "bad {kind:?} identity: {source}")
            }
            Self::EtfDecode { source } => {
                write!(f, "ETF decode error: {source}")
            }
            Self::BadCookieDigest => {
                write!(f, "cookie digest mismatch")
            }
            Self::BadHandshakeMessage { tag, expected } => {
                write!(
                    f,
                    "unexpected handshake tag {tag:#04x}; expected one of {expected:?}"
                )
            }
            Self::NameMismatch { expected, got } => {
                write!(
                    f,
                    "peer node name mismatch: expected {expected}, got {got:?}"
                )
            }
            Self::RequiredFlagMissing { flag } => {
                write!(f, "peer is missing required capability flag {flag:?}")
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
        }
    }
}

impl std::error::Error for DistError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::BadIdentity { source, .. } => Some(source),
            Self::EtfDecode { source } => Some(source),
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
