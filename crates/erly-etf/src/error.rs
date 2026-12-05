//! ETF decode errors.

use alloc::string::String;
use core::fmt;

/// Errors returned by the ETF decoder.
///
/// No `panic!` on user input; every malformed byte sequence surfaces as
/// a variant here. Cases rejected by design (atom-cache references,
/// `LOCAL_EXT`, removed `FUN_EXT`) carry dedicated variants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// Input was shorter than the format required.
    Truncated,
    /// The leading version byte was not 131 (empty input is
    /// [`DecodeError::Truncated`]).
    BadVersionByte(u8),
    /// Encountered a tag byte we do not decode.
    UnknownTag(u8),
    /// `ATOM_CACHE_REF` (tag 82) needs the per-message atom translation
    /// table. The context-free entry points reject it; the
    /// `decode_term_resolving_cache_refs` / `visit_term_resolving_cache_refs`
    /// entry points resolve it inline.
    AtomCacheRef,
    /// `LOCAL_EXT` (tag 121) is a deliberately opaque tag that only
    /// the matching local decoder can read.
    LocalExt,
    /// `FUN_EXT` (tag 117) was removed in OTP 23+ and is not
    /// supported.
    RemovedFunExt,
    /// A `RECORD_EXT` flags byte contained bits other than the
    /// exported marker. OTP 29 accepts only 0 and 1.
    InvalidRecordFlags(u8),
    /// Bytes in an atom payload were not valid UTF-8 (or did not
    /// satisfy the OTP atom-name length cap).
    InvalidAtom,
    /// A `FLOAT_EXT` ASCII payload was not a valid float string.
    InvalidLegacyFloat,
    /// A float payload (`NEW_FLOAT_EXT`, or the `FLOAT_EXT` ASCII form)
    /// decoded to a non-finite value (NaN or Infinity). OTP never emits
    /// non-finite floats via `term_to_binary/1`.
    NonFiniteFloat,
    /// A `MAP_EXT` payload contained two equal keys.
    DuplicateMapKey,
    /// A `NEWER_REFERENCE_EXT` payload declared more than 5 ID words
    /// (the OTP-26 cap under `DFLAG_V4_NC`).
    RefTooManyIds,
    /// `BIT_BINARY_EXT` carried a zero-length payload or a trailing-bits
    /// count outside 1..=8. Since OTP 29.0.5 (`dc1bf9344c`,
    /// `erts/emulator/beam/external.c`) a zero-byte `BIT_BINARY_EXT` is
    /// rejected; the empty bitstring is always encoded as `BINARY_EXT`
    /// (tag 109). Trailing-bits must be 1..=8 (8 is accepted for
    /// backwards compat even though canonical encoding uses `BINARY_EXT`).
    InvalidBitCount(u8),
    /// `decode_with_prefix` and the visitor's `visit_with_prefix`
    /// decoded one term but bytes remained in the input (for compressed
    /// payloads, the visitor also checks bytes after the zlib stream and
    /// inside the inflated body). The standalone `term_to_binary/1`
    /// form has a single term followed by EOF; trailing bytes signal a
    /// framing mistake or a run of concatenated version-free terms,
    /// which the caller decodes term by term via
    /// [`decode_term`](crate::decode_term). `decode_term` takes no
    /// version byte, so runs of standalone version-prefixed payloads
    /// need per-term framing by the caller instead.
    TrailingBytes(usize),
    /// A `COMPRESSED` term's declared decompressed byte count exceeded
    /// erly's 32 MiB resource-policy cap.
    CompressedTooLarge,
    /// `COMPRESSED` appeared anywhere other than directly after the
    /// standalone ETF version byte. OTP does not accept compressed terms
    /// nested in containers or through the no-version decode entry points.
    CompressedNotOuter,
    /// A `COMPRESSED` term was not decoded: its zlib stream was corrupt
    /// or invalid, or decompression support is unavailable because the
    /// crate was built without its `std` feature.
    Decompress(String),
    /// An `ATOM_CACHE_REF` reference index was out of range for the
    /// per-message atom translation table.
    InvalidAtomCacheRef {
        /// The out-of-range tix byte.
        tix: u8,
    },
    /// A `NEW_FUN_EXT` Pid position carried a tag that is neither
    /// `NEW_PID_EXT` nor `PID_EXT`. The typed pid reader rejects the
    /// observed tag at the read boundary, before any term decodes.
    NewFunPidExpected {
        /// The tag byte observed at the Pid position.
        observed_tag: u8,
    },
    /// A `NEW_FUN_EXT` declared more than OTP's `MAX_ARG` limit of 255
    /// free variables.
    NewFunTooManyFreeVars {
        /// The out-of-range count declared on the wire.
        declared: u32,
    },
    /// A legacy identity term (`PID_EXT`, `PORT_EXT`, `REFERENCE_EXT`, or
    /// `NEW_REFERENCE_EXT`) carried a 1-byte creation value outside the
    /// tiny-creation range 0..=3. OTP rejects these via `is_tiny_creation`
    /// in `external.c`; creation > 3 means the peer is using a format that
    /// cannot exist in a legal legacy encoding.
    InvalidCreation {
        /// The ETF tag byte of the enclosing identity term.
        tag: u8,
        /// The out-of-range creation byte value.
        value: u8,
    },
    /// A legacy reference encoding carried a first ID word outside the
    /// 18-bit range OTP accepts for `REFERENCE_EXT` and
    /// `NEW_REFERENCE_EXT`. `NEWER_REFERENCE_EXT` has distinct rules.
    InvalidLegacyReferenceFirstWord {
        /// The legacy reference tag (`REFERENCE_EXT` or
        /// `NEW_REFERENCE_EXT`).
        tag: u8,
        /// The out-of-range first ID word.
        value: u32,
    },
    /// An `EXPORT_EXT` arity decoded to an integer outside `0..=255`, or
    /// to a value of a non-integer type or beyond the shared integer
    /// reader's `i32` range. OTP decodes arity via the generic term
    /// decoder then validates `is_small(temp) && arity >= 0` (external.c)
    /// without an upper bound; the 255 cap reflects erly's `u8` storage
    /// for `Export::arity`, not OTP's decode path. A failed read of the
    /// field (truncated stream, over-cap digit array) surfaces its own
    /// error instead.
    InvalidExportArity,
    /// An integer-typed wire value (`SMALL_BIG_EXT` / `LARGE_BIG_EXT`) was a
    /// valid fixnum on OTP but its magnitude exceeded `i32`. Used by the
    /// `NewFun` `old_index` / `old_uniq` decode path; the erly-side fields
    /// are `i32`, so OTP fixnums above that range surface here rather than
    /// silently truncating.
    IntegerOutOfRangeI32,
    /// A `LARGE_BIG_EXT` declared a digit-byte count that exceeded the
    /// `BIG_ARITY_MAX * sizeof(ErtsDigit)` cap OTP applies in its sizing
    /// pass (`external.c::decoded_size`). On 64-bit BEAM this is 65535 * 8
    /// = 524280 bytes. Per the trust model, format crates trust the user's
    /// own toolchain; the cap is a correctness bound mirroring OTP's, not
    /// adversarial-input hardening.
    BigIntTooLarge {
        /// The declared digit-byte count from the wire.
        declared: usize,
        /// The cap OTP enforces: `BIG_ARITY_MAX * sizeof(ErtsDigit)`.
        cap: usize,
    },
    /// A `LARGE_TUPLE_EXT` declared an arity greater than OTP's
    /// `ERTS_MAX_TUPLE_SIZE` = `MAX_ARITYVAL` = `(1 << 24) - 1`
    /// = 16777215. This is the hard limit the BEAM tuple header (24-bit
    /// arityval) imposes; `SMALL_TUPLE_EXT`'s 1-byte arity cannot
    /// exceed it. Since OTP 29.0.5 the decoder
    /// rejects oversized arities instead of corrupting the heap pointer
    /// through a `Uint`/`Sint` mismatch.
    TupleArityTooLarge {
        /// The declared tuple arity from the wire.
        declared: u32,
        /// The cap OTP enforces: `(1 << 24) - 1`.
        cap: u32,
    },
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
            Self::InvalidRecordFlags(flags) => {
                write!(f, "RECORD_EXT flags byte {flags} has reserved bits set")
            }
            Self::InvalidAtom => f.write_str("atom payload was malformed"),
            Self::InvalidLegacyFloat => {
                f.write_str("FLOAT_EXT ASCII payload was not a valid float")
            }
            Self::NonFiniteFloat => {
                f.write_str("float value was NaN or Infinity; OTP does not emit non-finite floats")
            }
            Self::DuplicateMapKey => f.write_str("MAP_EXT contained duplicate keys"),
            Self::RefTooManyIds => f.write_str("reference ID-word count exceeds 5"),
            Self::InvalidBitCount(b) => write!(
                f,
                "BIT_BINARY_EXT payload was empty or trailing-bits count {b} is outside 1..=8"
            ),
            Self::TrailingBytes(n) => {
                write!(f, "{n} trailing byte(s) after decoded term")
            }
            Self::CompressedTooLarge => {
                f.write_str("COMPRESSED term declared uncompressed size exceeds 32 MiB cap")
            }
            Self::CompressedNotOuter => {
                f.write_str("COMPRESSED is valid only directly after the ETF version byte")
            }
            Self::Decompress(msg) => {
                write!(f, "COMPRESSED term not decoded: {msg}")
            }
            Self::InvalidAtomCacheRef { tix } => {
                write!(f, "ATOM_CACHE_REF index {tix} is out of range for attab")
            }
            Self::NewFunPidExpected { observed_tag } => write!(
                f,
                "NEW_FUN_EXT Pid position expected a Pid tag \
                 (103 PID_EXT or 88 NEW_PID_EXT), got tag {observed_tag}"
            ),
            Self::NewFunTooManyFreeVars { declared } => {
                write!(
                    f,
                    "NEW_FUN_EXT declared {declared} free variables, exceeding the limit of 255"
                )
            }
            Self::InvalidCreation { tag, value } => {
                write!(
                    f,
                    "legacy identity term (tag {tag}) has creation byte {value} outside the \
                     tiny-creation range 0..=3"
                )
            }
            Self::InvalidLegacyReferenceFirstWord { tag, value } => {
                write!(
                    f,
                    "legacy reference term (tag {tag}) has first ID word {value}, which exceeds \
                     the 18-bit range"
                )
            }
            Self::InvalidExportArity => {
                f.write_str("EXPORT_EXT arity is not a non-negative integer in 0..=255")
            }
            Self::IntegerOutOfRangeI32 => f.write_str("decoded integer value does not fit in i32"),
            Self::BigIntTooLarge { declared, cap } => {
                write!(
                    f,
                    "LARGE_BIG_EXT declared {declared}-byte digit array exceeds OTP cap of {cap} bytes"
                )
            }
            Self::TupleArityTooLarge { declared, cap } => {
                write!(
                    f,
                    "tuple arity {declared} exceeds OTP ERTS_MAX_TUPLE_SIZE cap of {cap}"
                )
            }
        }
    }
}

impl core::error::Error for DecodeError {}
