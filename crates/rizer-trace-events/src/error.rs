//! Error type for the trace-events reader.

use rizer_etf::TermDescription;
use std::fmt;

/// Errors produced by the framing iterator and event parser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TraceError {
    /// Fewer than 5 bytes remained when a frame header was expected.
    TruncatedFrameHeader {
        /// Number of bytes remaining in the input.
        remaining: usize,
    },

    /// The body of an Op==0 frame is shorter than the header's declared size.
    TruncatedFrameBody {
        /// Size declared in the frame header.
        declared_size: u32,
        /// Number of bytes remaining after the header.
        remaining: usize,
    },

    /// The frame header's Op byte was not 0 or 1.
    UnknownFrameOp {
        /// The unrecognised Op byte.
        op: u8,
    },

    /// ETF decoding of an Op==0 frame payload failed.
    Etf(rizer_etf::DecodeError),

    /// The decoded term did not match any known trace-message tuple shape.
    UnknownTraceShape {
        /// The raw decoded term.
        term: rizer_etf::Term,
    },

    /// The decoded term matched a known tag but a per-tag field had the wrong
    /// shape.
    InvalidTagPayload {
        /// The tag name (e.g. `"call"`, `"gc_minor_start"`).
        tag: &'static str,
        /// Human-readable description of the failure.
        detail: &'static str,
    },

    /// A `{trace, ...}` or `{trace_ts, ...}` tuple carried a tag atom that is
    /// not in the known set for this OTP version. This is distinct from
    /// `UnknownTraceShape` (the outer tuple matched `trace`/`trace_ts`; it is
    /// only the inner tag atom that is unrecognised).
    UnknownTraceTag {
        /// The unrecognised tag atom as a string.
        tag: String,
    },

    /// The tracee element of a `{trace, ...}` tuple was neither a pid nor a
    /// port.
    InvalidTracee,

    /// A BigInt value could not be represented as an `i64`. This fires when
    /// the BigInt has more than 8 magnitude bytes, when a positive value
    /// exceeds `i64::MAX`, or when a negative value is less than `i64::MIN`.
    /// Previously such values were silently truncated.
    BigIntOverflow {
        /// Field or position where the overflowing BigInt was encountered
        /// (e.g. `"timestamp monotonic component"`).
        context: &'static str,
        /// Diagnostic shape of the offending term.
        term: TermDescription,
    },
}

impl fmt::Display for TraceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedFrameHeader { remaining } => write!(
                f,
                "truncated frame header: {remaining} byte(s) remain, need 5"
            ),
            Self::TruncatedFrameBody {
                declared_size,
                remaining,
            } => write!(
                f,
                "truncated frame body: declared size {declared_size}, only {remaining} byte(s) remain"
            ),
            Self::UnknownFrameOp { op } => {
                write!(f, "unknown frame op byte {op} (expected 0 or 1)")
            }
            Self::Etf(e) => write!(f, "ETF decode error: {e}"),
            Self::UnknownTraceShape { .. } => {
                f.write_str("term did not match any known trace-message shape")
            }
            Self::InvalidTagPayload { tag, detail } => {
                write!(f, "invalid payload for tag `{tag}`: {detail}")
            }
            Self::UnknownTraceTag { tag } => {
                write!(f, "unrecognised trace tag `{tag}`")
            }
            Self::InvalidTracee => f.write_str("tracee element was neither a pid nor a port"),
            Self::BigIntOverflow { context, term } => write!(
                f,
                "BigInt value at {context} does not fit in i64 (term shape: {term:?})"
            ),
        }
    }
}

impl std::error::Error for TraceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Etf(e) => Some(e),
            _ => None,
        }
    }
}

impl From<rizer_etf::DecodeError> for TraceError {
    fn from(e: rizer_etf::DecodeError) -> Self {
        Self::Etf(e)
    }
}
