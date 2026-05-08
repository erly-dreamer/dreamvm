//! Error types for the EPMD sans-io client.

use std::fmt;

/// Errors returned by the EPMD encode and decode entry points.
///
/// Encode errors represent invalid inputs that are rejected before any
/// bytes reach the wire. Decode errors represent malformed or unexpected
/// bytes in a reply buffer.
#[derive(Debug)]
pub enum EpmdError {
    /// The decode input was shorter than the message body required.
    Truncated {
        /// Number of bytes required to complete the parse.
        needed: usize,
        /// Number of bytes actually present in the buffer.
        got: usize,
    },
    /// The first byte of the reply was not one of the expected tags for
    /// this transaction.
    ///
    /// `expected` lists the valid tags for the decode entry point that
    /// raised this error (e.g. `&[118, 121]` for
    /// `decode_register_response`).
    BadResponseTag {
        /// The set of tag bytes the decoder expected.
        expected: &'static [u8],
        /// The tag byte that was actually present.
        got: u8,
    },
    /// The request builder rejected a node name longer than 255 bytes.
    ///
    /// Reference: `epmd_srv.c:1378-1380` (post-decode validation of
    /// `ALIVE2_REQ`); `epmd_srv.c:870` (parallel cap on
    /// `PORT_PLEASE2_REQ`). Rejected at encode time so a bad input
    /// never reaches the wire.
    NameLengthExceeded {
        /// The length of the rejected name in bytes.
        len: usize,
        /// The maximum permitted length.
        max: usize,
    },
    /// The request builder rejected a node name containing ASCII NUL
    /// (byte 0).
    ///
    /// Reference: `epmd_srv.c:807-811` (per-byte scan on `ALIVE2_REQ`);
    /// `epmd_srv.c:857-862` (parallel scan on `PORT_PLEASE2_REQ`).
    NameContainsNul {
        /// The byte position (0-based) of the first NUL character.
        position: usize,
    },
    /// A reply field that was expected to be valid UTF-8 was not.
    BadUtf8InResponse {
        /// The underlying UTF-8 decode error.
        source: std::str::Utf8Error,
    },
    /// A line in a `NAMES_RESP` reply did not match the expected
    /// `name <Name> at port <Port>\n` format.
    ///
    /// The OTP client silently drops malformed lines
    /// (`erl_epmd.erl:697`); this crate surfaces them so regressions in
    /// the format are visible to consumers.
    MalformedNamesLine {
        /// The malformed line text.
        line: String,
    },
    /// The kill reply was neither `b"OK"` nor `b"NO"`.
    ///
    /// Reference: `epmd_srv.c:1018-1037`.
    KillResponseUnknown {
        /// The two bytes of the unrecognised reply.
        bytes: [u8; 2],
    },
    /// The encoder rejected a `RegisterRequest` because its body would
    /// exceed the 2-byte length-prefix capacity (`u16::MAX`). Fires
    /// when `req.extra` is large enough that
    /// `13 + name.len() + extra.len() > 65535`.
    RequestTooLong {
        /// The body length the request would have produced, in bytes.
        body_len: usize,
        /// The maximum permitted body length (`u16::MAX`).
        max: usize,
    },
}

impl fmt::Display for EpmdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated { needed, got } => {
                write!(f, "EPMD reply truncated: needed {needed} bytes, got {got}")
            }
            Self::BadResponseTag { expected, got } => write!(
                f,
                "unexpected EPMD response tag {got:#04x}; \
                 expected one of {expected:?}"
            ),
            Self::NameLengthExceeded { len, max } => {
                write!(f, "node name is {len} bytes; EPMD limit is {max} bytes")
            }
            Self::NameContainsNul { position } => write!(
                f,
                "node name contains NUL byte at position {position}; \
                 EPMD rejects names with embedded NUL characters"
            ),
            Self::BadUtf8InResponse { source } => {
                write!(f, "EPMD response contained invalid UTF-8: {source}")
            }
            Self::MalformedNamesLine { line } => write!(
                f,
                "NAMES_RESP line did not match \
                 `name <Name> at port <Port>`: {line:?}"
            ),
            Self::KillResponseUnknown { bytes } => write!(
                f,
                "unrecognised KILL reply {bytes:?}; expected b\"OK\" or b\"NO\""
            ),
            Self::RequestTooLong { body_len, max } => write!(
                f,
                "EPMD request body is {body_len} bytes; the 2-byte length \
                 prefix caps the body at {max} bytes"
            ),
        }
    }
}

impl std::error::Error for EpmdError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::BadUtf8InResponse { source } => Some(source),
            _ => None,
        }
    }
}
