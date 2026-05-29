//! The `Term` enum and its associated wire-format data carriers.
//!
//! Per the scope doc, identity types (`Pid`, `Port`, `Ref`) come from
//! [`erly_symbols`] and are carried verbatim. Wire-format-only
//! shapes (`BigInt`, `Export`, `NewFun`, `EtfFloat`) live here.

use std::hash::{Hash, Hasher};

use erly_symbols::{Atom, Pid, Port, Ref};

/// An Erlang term as it appears on the wire.
///
/// Variants cover the OTP-29 tag set in scope per the crate's scope
/// doc. Legacy tags are widened at decode time so consumers see only
/// canonical OTP-26+ shapes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Term {
    /// `SMALL_INTEGER_EXT` (97). Unsigned byte value.
    SmallInteger(u8),
    /// `INTEGER_EXT` (98). 32-bit signed.
    Integer(i32),
    /// `SMALL_BIG_EXT` (110) and `LARGE_BIG_EXT` (111).
    BigInt(BigInt),
    /// `NEW_FLOAT_EXT` (70). Legacy `FLOAT_EXT` (99) decodes into this
    /// variant after parsing the ASCII string representation. Stored
    /// in [`EtfFloat`] so equality and hashing are bit-equal: two
    /// terms that encode to the same wire bytes compare equal,
    /// including matching `NaN` bit patterns.
    Float(EtfFloat),
    /// `ATOM_UTF8_EXT` (118), `SMALL_ATOM_UTF8_EXT` (119). Legacy
    /// `ATOM_EXT` (100) and `SMALL_ATOM_EXT` (115) widen into this
    /// variant via [`Atom::from_latin1`].
    Atom(Atom),
    /// `SMALL_TUPLE_EXT` (104), `LARGE_TUPLE_EXT` (105).
    Tuple(Vec<Term>),
    /// `NIL_EXT` (106). The empty list `[]`.
    Nil,
    /// `LIST_EXT` (108) including improper lists. `STRING_EXT` (107)
    /// decodes into this variant as a list of [`Term::SmallInteger`]
    /// for byte-for-byte parity with `binary_to_term/1`.
    List {
        /// The list elements in order.
        elements: Vec<Term>,
        /// The list tail. `Term::Nil` for proper lists; any term for
        /// improper lists like `[1 | 2]`.
        tail: Box<Term>,
    },
    /// `BINARY_EXT` (109). Raw byte string.
    Binary(Vec<u8>),
    /// `BIT_BINARY_EXT` (77). Bit-shaped binary where the trailing
    /// byte carries fewer than 8 significant bits. Construct via
    /// [`BitBinary::new`] to enforce the `bits_in_last_byte`
    /// invariant.
    BitBinary(BitBinary),
    /// `MAP_EXT` (116). Key-value pairs in insertion order. OTP
    /// rejects duplicate keys at decode; so do we.
    Map(Vec<(Term, Term)>),
    /// `RECORD_EXT` (67). OTP 29 native record instance.
    NativeRecord(NativeRecord),
    /// `NEW_PID_EXT` (88). Legacy `PID_EXT` (103) widens into this
    /// variant.
    Pid(Pid),
    /// `V4_PORT_EXT` (120). Legacy `NEW_PORT_EXT` (89) widens.
    Port(Port),
    /// `NEWER_REFERENCE_EXT` (90). Legacy `REFERENCE_EXT` (101) and
    /// `NEW_REFERENCE_EXT` (114) widen into this variant.
    Reference(Ref),
    /// `EXPORT_EXT` (113). A `fun M:F/A` reference.
    Export(Export),
    /// `NEW_FUN_EXT` (112). A compiled-fun reference with free
    /// variables.
    NewFun(NewFun),
    /// `ATOM_CACHE_REF` (tag 82). An unresolved atom-cache reference
    /// as used inside distribution-layer message bodies when
    /// `DFLAG_DIST_HDR_ATOM_CACHE` is negotiated.
    ///
    /// The payload byte is the per-message internal reference index
    /// (0..N-1 from the distribution header's ref list).  The decoders
    /// ([`decode_term`](crate::decode_term) and
    /// [`decode_term_resolving_cache_refs`](crate::decode_term_resolving_cache_refs)) never
    /// produce this variant directly; it is available for callers that
    /// construct or inspect terms containing unresolved cache refs.
    AtomCacheRef(u8),
}

/// IEEE 754 double wrapped for bit-equal `PartialEq`, `Eq`, and
/// `Hash` semantics suitable for ETF round-trip and map-key
/// deduplication. `IEEE` `==` (which makes `NaN != NaN`) is the
/// wrong relation for a wire-format value: two `Term`s that encode
/// to the same bytes should be equal regardless of NaN payload.
///
/// Construction enforces that the value is finite: OTP's
/// `term_to_binary/1` never emits NaN or Infinity, and the decoder
/// rejects them. Use [`EtfFloat::try_from`] to construct from an
/// `f64`; an infallible [`From<f64>`] is intentionally absent so
/// non-finite values cannot enter the `Term` graph.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(into = "f64"))]
pub struct EtfFloat(pub(crate) f64);

impl EtfFloat {
    /// Returns the wrapped `f64` value.
    pub fn value(self) -> f64 {
        self.0
    }
}

impl PartialEq for EtfFloat {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}

impl Eq for EtfFloat {}

impl Hash for EtfFloat {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.to_bits().hash(state);
    }
}

/// Error returned when attempting to construct an [`EtfFloat`] from
/// a non-finite `f64` (NaN or Infinity).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NonFiniteFloatError;

impl std::fmt::Display for NonFiniteFloatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EtfFloat requires a finite f64 value (not NaN or Infinity)")
    }
}

impl std::error::Error for NonFiniteFloatError {}

impl TryFrom<f64> for EtfFloat {
    type Error = NonFiniteFloatError;

    fn try_from(f: f64) -> Result<Self, Self::Error> {
        if f.is_finite() {
            Ok(EtfFloat(f))
        } else {
            Err(NonFiniteFloatError)
        }
    }
}

impl From<EtfFloat> for f64 {
    fn from(ef: EtfFloat) -> f64 {
        ef.0
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for EtfFloat {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let f = f64::deserialize(deserializer)?;
        EtfFloat::try_from(f).map_err(serde::de::Error::custom)
    }
}

/// Error returned when attempting to construct a [`BitBinary`] with
/// an invalid `bits_in_last_byte` value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidBitCountError(pub u8);

impl std::fmt::Display for InvalidBitCountError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "bits_in_last_byte {} is invalid (must be 1..=8, or 0 only for empty bytes)",
            self.0
        )
    }
}

impl std::error::Error for InvalidBitCountError {}

/// Sign of a [`BigInt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Sign {
    /// Positive (`Sign` byte 0 in the wire format).
    Positive,
    /// Negative (`Sign` byte 1 in the wire format).
    Negative,
}

/// A bit-shaped binary (`BIT_BINARY_EXT`, tag 77).
///
/// The last byte carries `bits_in_last_byte` significant bits in its
/// most-significant positions. OTP's rule: `bits_in_last_byte` must
/// be in `1..=8` for non-empty byte buffers; 0 is valid only when
/// `bytes` is empty (empty bitstring). Use [`BitBinary::new`] to
/// construct.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(into = "BitBinaryParts"))]
pub struct BitBinary {
    bytes: Vec<u8>,
    bits_in_last_byte: u8,
}

impl BitBinary {
    /// Construct a `BitBinary`, enforcing the OTP bit-count rule.
    ///
    /// `bits_in_last_byte` must be in `1..=8` for non-empty `bytes`.
    /// `bits_in_last_byte == 0` is accepted only when `bytes` is
    /// empty (empty bitstring: `<<>>`).
    pub fn new(bytes: Vec<u8>, bits_in_last_byte: u8) -> Result<Self, InvalidBitCountError> {
        let valid = if bytes.is_empty() {
            bits_in_last_byte == 0
        } else {
            (1..=8).contains(&bits_in_last_byte)
        };
        if valid {
            Ok(BitBinary {
                bytes,
                bits_in_last_byte,
            })
        } else {
            Err(InvalidBitCountError(bits_in_last_byte))
        }
    }

    /// The byte buffer.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Number of significant bits in the final byte.
    ///
    /// In the range `1..=8` for non-empty buffers; `0` only for
    /// empty bitstrings.
    pub fn bits_in_last_byte(&self) -> u8 {
        self.bits_in_last_byte
    }

    /// Consume into `(bytes, bits_in_last_byte)`.
    pub fn into_parts(self) -> (Vec<u8>, u8) {
        (self.bytes, self.bits_in_last_byte)
    }
}

/// Shadow type for serde: the flat struct form that `BitBinary`
/// serializes into and deserializes from. Construction invariants
/// on `BitBinary` are enforced by [`BitBinary::new`] on deserialize.
#[cfg(feature = "serde")]
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct BitBinaryParts {
    bytes: Vec<u8>,
    bits_in_last_byte: u8,
}

#[cfg(feature = "serde")]
impl From<BitBinary> for BitBinaryParts {
    fn from(bb: BitBinary) -> Self {
        BitBinaryParts {
            bytes: bb.bytes,
            bits_in_last_byte: bb.bits_in_last_byte,
        }
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for BitBinary {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let parts = BitBinaryParts::deserialize(deserializer)?;
        BitBinary::new(parts.bytes, parts.bits_in_last_byte).map_err(serde::de::Error::custom)
    }
}

/// A multi-precision integer in ETF wire shape.
///
/// `digits` are little-endian base-256 (`d[0]` is least significant).
/// No arithmetic operations are provided; this crate carries the wire
/// value as data. Consumers that need arithmetic convert to
/// `num-bigint` (or similar) at the boundary.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BigInt {
    /// Sign of the value.
    pub sign: Sign,
    /// Little-endian base-256 digits.
    pub digits: Vec<u8>,
}

/// A native record instance, the `RECORD_EXT` (67) shape introduced
/// in OTP 29.
///
/// `fields` preserves the wire order emitted by OTP for the record
/// definition. Each entry carries the field name and its value.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct NativeRecord {
    /// Module where the native record is defined.
    pub module: Atom,
    /// Native record name.
    pub name: Atom,
    /// Whether the native record definition is exported.
    pub is_exported: bool,
    /// Field names and values in record-definition order.
    pub fields: Vec<(Atom, Term)>,
}

/// A `fun M:F/A` reference, the `EXPORT_EXT` (113) shape.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Export {
    /// Module the function lives in.
    pub module: Atom,
    /// Function name.
    pub function: Atom,
    /// Arity. OTP caps function arity at 255; the wire format uses
    /// a `SMALL_INTEGER_EXT` so the value is `0..=255`.
    pub arity: u8,
}

/// A compiled-fun reference, the `NEW_FUN_EXT` (112) shape.
///
/// All fields are wire-level; consumers analysing fun semantics use
/// `module`, `index`, and `uniq` together as the canonical fun
/// identity.
///
/// `num_free` is derived from `free_vars.len()` and is not a
/// separate field: the encoder writes `free_vars.len() as u32` on
/// the wire; the decoder checks that the declared count matches the
/// number of free variables actually decoded. This eliminates the
/// inconsistency where a manually-constructed `NewFun` could carry
/// `num_free != free_vars.len()`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct NewFun {
    /// Total byte size of the encoded fun, including the size field
    /// itself. Populated on decode; **the encoder ignores this value
    /// and recomputes it** so callers constructing a `NewFun` can
    /// leave it at `0` without affecting wire output. Useful for
    /// skip-decode in chained payloads.
    pub size: u32,
    /// Arity of the fun.
    pub arity: u8,
    /// 16-byte MD5 of the compiled fun body.
    pub uniq: [u8; 16],
    /// Index of the fun within its defining module.
    pub index: u32,
    /// Defining module's atom.
    pub module: Atom,
    /// Legacy index field (kept for round-trip parity).
    pub old_index: i32,
    /// Legacy uniq field (kept for round-trip parity).
    pub old_uniq: i32,
    /// Pid of the process that originally created the fun.
    pub pid: Pid,
    /// The captured free variables, in order. `num_free` on the wire
    /// is derived from `free_vars.len()` at encode time.
    pub free_vars: Vec<Term>,
}

impl NewFun {
    /// Number of captured free variables. Derived from
    /// `free_vars.len()`; always consistent with the slice.
    pub fn num_free(&self) -> u32 {
        self.free_vars.len() as u32
    }
}
