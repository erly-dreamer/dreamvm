//! Errors for the EPMD daemon state machine.
//!
//! The daemon trusts authenticated-peer framing (per the erly trust
//! model: protocol crates surface decode errors as typed values, never
//! panics). A malformed request frame produces a [`RequestError`]; the
//! tokio driver maps that onto OTP's "silently drop and keep reading"
//! behaviour (`epmd_srv.c:do_request` `return`s on every malformed input
//! without replying).

use std::fmt;

/// A request frame could not be decoded into a known EPMD request.
///
/// Mirrors the conditions on which OTP's `epmd_srv.c::do_request`
/// abandons a request without replying: an empty frame, an unknown tag
/// byte, a body shorter than the fixed header the tag requires, or an
/// internal length field that overruns the frame.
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
        /// The actual frame length.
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
            Self::NameContainsNul { position } => write!(
                f,
                "node name contains NUL byte at position {position}; EPMD rejects it"
            ),
            Self::BadUtf8InName => f.write_str("node name in EPMD request was not valid UTF-8"),
        }
    }
}

impl std::error::Error for RequestError {}
