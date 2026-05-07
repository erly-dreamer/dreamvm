//! The `Term` enum and its associated wire-format data carriers.
//!
//! Per the scope doc, identity types (`Pid`, `Port`, `Ref`) come from
//! [`rizer_symbols`] and are carried verbatim. Wire-format-only
//! shapes (`BigInt`, `Export`, `NewFun`, `EtfFloat`) live here.

use std::hash::{Hash, Hasher};

use rizer_symbols::{Atom, Pid, Port, Ref};

/// An Erlang term as it appears on the wire.
///
/// Variants cover the OTP-28 tag set in scope per the crate's scope
/// doc. Legacy tags are widened at decode time so consumers see only
/// canonical OTP-26+ shapes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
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
    /// byte carries fewer than 8 significant bits.
    BitBinary {
        /// The byte buffer.
        bytes: Vec<u8>,
        /// Number of significant bits in the final byte, in `1..=8`.
        bits_in_last_byte: u8,
    },
    /// `MAP_EXT` (116). Key-value pairs in insertion order. OTP
    /// rejects duplicate keys at decode; so do we.
    Map(Vec<(Term, Term)>),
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
}

/// IEEE 754 double wrapped for bit-equal `PartialEq`, `Eq`, and
/// `Hash` semantics suitable for ETF round-trip and map-key
/// deduplication. `IEEE` `==` (which makes `NaN != NaN`) is the
/// wrong relation for a wire-format value: two `Term`s that encode
/// to the same bytes should be equal regardless of NaN payload.
#[derive(Debug, Clone, Copy)]
pub struct EtfFloat(pub f64);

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

impl From<f64> for EtfFloat {
    fn from(f: f64) -> Self {
        EtfFloat(f)
    }
}

/// Sign of a [`BigInt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Sign {
    /// Positive (`Sign` byte 0 in the wire format).
    Positive,
    /// Negative (`Sign` byte 1 in the wire format).
    Negative,
}

/// A multi-precision integer in ETF wire shape.
///
/// `digits` are little-endian base-256 (`d[0]` is least significant).
/// No arithmetic operations are provided; this crate carries the wire
/// value as data. Consumers that need arithmetic convert to
/// `num-bigint` (or similar) at the boundary.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BigInt {
    /// Sign of the value.
    pub sign: Sign,
    /// Little-endian base-256 digits.
    pub digits: Vec<u8>,
}

/// A `fun M:F/A` reference, the `EXPORT_EXT` (113) shape.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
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
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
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
    /// Number of free variables captured.
    pub num_free: u32,
    /// Defining module's atom.
    pub module: Atom,
    /// Legacy index field (kept for round-trip parity).
    pub old_index: i32,
    /// Legacy uniq field (kept for round-trip parity).
    pub old_uniq: i32,
    /// Pid of the process that originally created the fun.
    pub pid: Pid,
    /// The captured free variables, in order.
    pub free_vars: Vec<Term>,
}
