//! Errors for the EPMD daemon state machine.
//!
//! Per the erly trust model, protocol crates surface decode errors as
//! typed values, never panics: a malformed request frame produces a
//! [`RequestError`], and the tokio driver answers it the way OTP
//! answers a request it cannot serve: no reply, and the connection is
//! closed (`epmd_srv.c::do_request` `return`s on malformed input
//! without replying, and the caller closes the socket).
//!
//! The daemon itself performs no authentication and no framing: input
//! parsing starts from the already-framed body the driver hands it.
//! Connection admission policy (frame-size caps such as
//! [`crate::host::MAX_REQUEST_BODY`], idle timeouts) belongs to the
//! driver that owns the socket.

use std::fmt;

use crate::NameLimitKind;

/// A request frame could not be decoded into a known EPMD request.
///
/// Mirrors the conditions on which OTP's `epmd_srv.c::do_request`
/// abandons a request without replying: an empty frame, an unknown tag
/// byte, a body shorter than the fixed header the tag requires, an
/// internal length field that overruns the frame, or a name / extra /
/// discriminator value rejected by the daemon's validators.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestError {
    /// The request frame was empty (no tag byte).
    ///
    /// Reference: `epmd_srv.c:758` (`switch (*buf)` requires at least the
    /// tag byte).
    Empty,
    /// The tag byte is not one this daemon serves.
    ///
    /// Reference: `epmd_srv.c:1084-1085` (`default: "got garbage"`).
    UnknownTag {
        /// The unrecognised leading tag byte.
        tag: u8,
    },
    /// The frame was shorter than the fixed header the tag requires.
    ///
    /// Reference: the per-tag `bsize <= N` guards in `do_request`
    /// (`epmd_srv.c:771` for `ALIVE2_REQ`, `:851` for `PORT2_REQ`,
    /// `:1050` for `STOP_REQ`).
    Truncated {
        /// The tag whose handler rejected the short frame.
        tag: u8,
        /// The minimum frame length the handler required.
        needed: usize,
        /// The frame extent the handler compared against `needed`: the
        /// raw frame length for `ALIVE2_REQ`, the terminator-normalized
        /// length (tag plus surviving name bytes) for the name-bearing
        /// tags.
        got: usize,
    },
    /// An internal length field (name length or extra length in an
    /// `ALIVE2_REQ`) overran the frame.
    ///
    /// Reference: `epmd_srv.c:796-805` (`namelen + 13 > bsize` and
    /// `extralen + namelen + 13 > bsize`).
    FieldOverrun {
        /// The field whose length overran: `"name"` or `"extra"`.
        field: &'static str,
    },
    /// A node name exceeded one of OTP's EPMD limits.
    ///
    /// Reference: `epmd_srv.c:869-873` (`PORT2_REQ`) and
    /// `epmd_srv.c:1371-1385` (`ALIVE2_REQ` via `node_reg2`).
    NameLengthExceeded {
        /// Which cap was exceeded: bytes or characters.
        kind: NameLimitKind,
        /// The rejected length in the unit indicated by `kind`.
        len: usize,
        /// The maximum permitted length in that unit.
        max: usize,
    },
    /// An `ALIVE2_REQ` extra field exceeded the daemon's MAXSYMLEN cap.
    ///
    /// Reference: `epmd_srv.c:1387-1392`.
    ExtraLengthExceeded {
        /// The rejected extra length in bytes.
        len: usize,
        /// The maximum permitted byte length.
        max: usize,
    },
    /// A node name in the request contained an ASCII NUL byte.
    ///
    /// Reference: `epmd_srv.c:807-811` (`ALIVE2_REQ`), `:857-862`
    /// (`PORT2_REQ`).
    NameContainsNul {
        /// The byte position (0-based, within the name) of the first NUL.
        position: usize,
    },
    /// A node name was not valid UTF-8.
    ///
    /// OTP runs `verify_utf8` on names (`epmd_srv.c:869`, `:1378`); a
    /// name that fails is rejected.
    BadUtf8InName,
    /// An `ALIVE2_REQ` carried an unknown node-type byte.
    UnknownNodeType {
        /// The unrecognised byte value.
        value: u8,
    },
    /// An `ALIVE2_REQ` carried an unknown protocol byte.
    UnknownProtocol {
        /// The unrecognised byte value.
        value: u8,
    },
}

impl fmt::Display for RequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("EPMD request frame was empty (no tag byte)"),
            Self::UnknownTag { tag } => {
                write!(f, "unknown EPMD request tag {tag:#04x}")
            }
            Self::Truncated { tag, needed, got } => write!(
                f,
                "EPMD request {tag:#04x} truncated: needed {needed} bytes, got {got}"
            ),
            Self::FieldOverrun { field } => {
                write!(f, "EPMD ALIVE2_REQ {field} length overruns the frame")
            }
            Self::NameLengthExceeded { kind, len, max } => {
                write!(f, "node name is {len} {kind}; EPMD limit is {max} {kind}")
            }
            Self::ExtraLengthExceeded { len, max } => write!(
                f,
                "extra field is {len} bytes; EPMD MAXSYMLEN limit is {max} bytes"
            ),
            Self::NameContainsNul { position } => write!(
                f,
                "node name contains NUL byte at position {position}; EPMD rejects it"
            ),
            Self::BadUtf8InName => f.write_str("node name in EPMD request was not valid UTF-8"),
            Self::UnknownNodeType { value } => write!(
                f,
                "ALIVE2_REQ contained unknown NodeType byte {value:#04x}; expected 77 or 72"
            ),
            Self::UnknownProtocol { value } => write!(
                f,
                "ALIVE2_REQ contained unknown Protocol byte {value:#04x}; expected 0"
            ),
        }
    }
}

impl std::error::Error for RequestError {}
