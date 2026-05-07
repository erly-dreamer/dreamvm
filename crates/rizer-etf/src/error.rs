//! ETF decode errors.

use std::fmt;

/// Errors returned by the ETF decoder.
///
/// No `panic!` on user input; every malformed byte sequence surfaces
/// here. See the scope doc's "Out of scope" section for the cases we
/// reject by design (atom-cache references, `LOCAL_EXT`, removed
/// `FUN_EXT`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// Input was shorter than the format required.
    Truncated,
    /// The leading version byte (131) was missing or wrong.
    BadVersionByte(u8),
    /// Encountered a tag byte we do not decode.
    UnknownTag(u8),
    /// `ATOM_CACHE_REF` (tag 82) requires connection state; the dist
    /// crate must resolve it before bytes reach this decoder.
    AtomCacheRef,
    /// `LOCAL_EXT` (tag 121) is a deliberately opaque tag that only
    /// the matching local decoder can read.
    LocalExt,
    /// `FUN_EXT` (tag 117) was removed in OTP 23+ and is not
    /// supported.
    RemovedFunExt,
    /// Bytes in an atom payload were not valid UTF-8 (or did not
    /// satisfy the OTP atom-name length cap).
    InvalidAtom,
    /// A `FLOAT_EXT` ASCII payload was not a valid float string.
    InvalidLegacyFloat,
    /// A `MAP_EXT` payload contained two equal keys.
    DuplicateMapKey,
    /// A `NEWER_REFERENCE_EXT` payload declared more than 5 ID words
    /// (the OTP-26 cap under `DFLAG_V4_NC`).
    RefTooManyIds,
    /// A pid / port / ref carried `creation = 0`, which OTP reserves.
    ReservedCreation,
    /// Nested-term depth exceeded the configured cap. Defensive
    /// against malformed inputs that would otherwise overflow the
    /// stack.
    DepthExceeded,
    /// `BIT_BINARY_EXT` carried a trailing-bits count outside the
    /// valid range `1..=8`.
    InvalidBitCount(u8),
    /// `decode_with_prefix` decoded a term but bytes remained in
    /// the input. The standalone `term_to_binary/1` form has a
    /// single term followed by EOF; trailing bytes signal a framing
    /// mistake or concatenated payload that the caller should
    /// handle via [`decode_term`] instead.
    TrailingBytes(usize),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("input ended mid-term"),
            Self::BadVersionByte(b) => write!(f, "expected version byte 131, got {b}"),
            Self::UnknownTag(t) => write!(f, "unknown ETF tag {t}"),
            Self::AtomCacheRef => f.write_str("ATOM_CACHE_REF requires connection state"),
            Self::LocalExt => f.write_str("LOCAL_EXT is opaque to non-local decoders"),
            Self::RemovedFunExt => f.write_str("FUN_EXT (tag 117) was removed in OTP 23"),
            Self::InvalidAtom => f.write_str("atom payload was malformed"),
            Self::InvalidLegacyFloat => {
                f.write_str("FLOAT_EXT ASCII payload was not a valid float")
            }
            Self::DuplicateMapKey => f.write_str("MAP_EXT contained duplicate keys"),
            Self::RefTooManyIds => f.write_str("reference ID-word count exceeds 5"),
            Self::ReservedCreation => f.write_str("identity term carried reserved creation=0"),
            Self::DepthExceeded => f.write_str("term depth exceeded the decoder cap"),
            Self::InvalidBitCount(b) => {
                write!(f, "BIT_BINARY_EXT trailing-bits count {b} not in 1..=8")
            }
            Self::TrailingBytes(n) => {
                write!(f, "{n} trailing byte(s) after decoded term")
            }
        }
    }
}

impl std::error::Error for DecodeError {}
