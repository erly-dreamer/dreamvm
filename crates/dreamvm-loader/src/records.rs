//! Native-record definition decoding for the OTP 29 `"Recs"` chunk.
//!
//! # What this is
//!
//! OTP 29 stores each module's native-record *definitions* in a dedicated
//! `"Recs"` beam chunk, emitted by the compiler's `beam_asm:build_record_chunk`
//! pass. The chunk header is three big-endian `u32`s: a version word, the
//! record count, and the total field count, followed by one *beam-encoded
//! instruction* per record. The compiler reuses the `call_last/3` opcode purely
//! because it has three operands; the operands are:
//!
//! ```text
//!   {call_last, {atom, Name}, {atom, IsExported},
//!               {list, [{atom, FieldName}, Default | Absent, ...]}}
//! ```
//!
//! where `Default` is a `{literal, Term}` operand and `Absent` (a mandatory
//! field with no default) is a bare `u`-tagged `0`.
//!
//! # Why a local decoder
//!
//! The compact-term operand encoding is `pub(crate)` inside
//! `erly-beam-disasm` (its `Cursor::decode_operand`), so it cannot be reused
//! from here. Rather than reach across the erly repo boundary, this module
//! mirrors the subset of the compact-term reader the `"Recs"` chunk
//! actually uses: the `u`/`i`/`a` primary tags plus the `z=1` (list) and `z=4`
//! (literal) extended tags. The authoritative decoder for the `Code` chunk
//! stays in `erly-beam-disasm`.
//!
//! Inline defaults remain raw `erly_etf::Term` values. LitT-backed defaults
//! retain their exact source index beside the resolved portable value so IR
//! lowering cannot replace occurrence provenance with semantic equality.

use erly_beam_disasm::LiteralIndex;
use erly_etf::Term;
use erly_symbols::Atom;

const RECORD_CHUNK_VERSION: u32 = 0;
const RECORD_DEFINITION_OPCODE: u8 = 5;

/// Magnitude bytes an extended-length compact term carries beyond the size its
/// prefix states (`beam_file.c`'s `size_base` for the `n == 7` form).
const EXTENDED_LENGTH_BASE: u64 = 9;

/// The largest extended length OTP admits: `beamreader_read_tagged` asserts
/// `unpacked_size < ERTS_SINT32_MAX - size_base`.
const MAX_EXTENDED_LENGTH: u64 = i32::MAX as u64 - EXTENDED_LENGTH_BASE;

/// OTP's 64-bit fixnum bounds (`erl_term.h`: `SMALL_BITS` is `64 - 4`, and
/// `MAX_SMALL` / `MIN_SMALL` derive from it). The `"Recs"` decoder needs them
/// because OTP's normalization check for multi-byte integers only applies on
/// the bignum path.
const MAX_SMALL: i64 = (1 << (SMALL_BITS - 1)) - 1;
const MIN_SMALL: i64 = -(1 << (SMALL_BITS - 1));
const SMALL_BITS: u32 = 64 - 4;

/// A decoded native-record definition from the `"Recs"` chunk.
#[derive(Debug, Clone)]
pub struct RawRecordDef {
    /// The record name.
    pub name: Atom,
    /// Whether the record is exported (`-export_record`).
    pub is_exported: bool,
    /// Fields in the compiler-emitted (definition) order, each with its
    /// optional default value. A `None` default is a mandatory field: creating
    /// the record without setting it raises `error:{novalue, ...}`.
    pub fields: Vec<RawRecordField>,
}

/// One field of a [`RawRecordDef`].
#[derive(Debug, Clone)]
pub struct RawRecordField {
    /// The field name.
    pub name: Atom,
    /// The field's default value literal, or `None` for a mandatory field.
    pub default: Option<RawRecordDefault>,
}

/// One native-record default before runtime literal activation.
#[derive(Debug, Clone)]
pub enum RawRecordDefault {
    /// Value carried directly by the Recs compact operand.
    Inline(Term),
    /// Exact LitT root selected by the Recs operand.
    Literal {
        /// Source table identity, independent of value equality.
        index: LiteralIndex,
        /// Resolved portable value used while validating and activating the image.
        value: Term,
    },
}

/// A malformed `"Recs"` chunk.
#[derive(Debug, thiserror::Error)]
pub enum RecordChunkError {
    /// The chunk ended before a complete structure could be read.
    #[error("truncated Recs chunk at offset {0}")]
    Truncated(usize),
    /// The chunk uses a format version this loader does not understand.
    #[error("Recs chunk version {0} is not supported")]
    UnsupportedVersion(u32),
    /// A compact integer does not fit the integer type required by the format.
    #[error("Recs chunk integer is out of range at offset {0}")]
    IntegerOutOfRange(usize),
    /// A multi-byte integer carried redundant leading zero bytes. OTP's
    /// `marshal_integer` treats this as a corrupt file rather than decoding
    /// the value it happens to spell.
    #[error("Recs chunk integer is not normalized at offset {0}")]
    NotNormalized(usize),
    /// An atom operand referenced an index outside the atom table.
    #[error("Recs chunk atom index {0} out of range")]
    AtomOutOfRange(u64),
    /// A literal operand referenced an index outside the literal table.
    #[error("Recs chunk literal index {0} out of range")]
    LiteralOutOfRange(u64),
    /// An operand carried a compact-term tag the record decoder does not model.
    #[error("Recs chunk: unexpected operand tag {tag} at offset {offset}")]
    UnexpectedTag {
        /// The compact-term tag byte's low bits (or extended sub-tag).
        tag: u8,
        /// Byte offset into the chunk where the tag was read.
        offset: usize,
    },
    /// A record definition did not start with the opcode used by OTP.
    #[error("Recs chunk: expected opcode 5, found {opcode} at offset {offset}")]
    UnexpectedOpcode {
        /// The opcode byte found in the chunk.
        opcode: u8,
        /// Byte offset into the chunk where the opcode was read.
        offset: usize,
    },
    /// The decoded definitions disagree with the header's field count.
    #[error("Recs chunk declares {declared} fields but contains {decoded} decoded fields")]
    FieldCountMismatch {
        /// Total field count declared by the chunk header.
        declared: u32,
        /// Total field count found in the decoded definitions.
        decoded: usize,
    },
    /// Bytes remain after all definitions declared by the header.
    #[error("Recs chunk has trailing data at offset {0}")]
    TrailingData(usize),
    /// The record-defining instruction was not the expected shape.
    #[error("Recs chunk: malformed record definition at offset {0}")]
    Malformed(usize),
}

/// One decoded compact-term operand -- only the shapes the `"Recs"` chunk uses.
///
/// A field default is emitted by the compiler as `{literal, Val}`; `beam_asm`
/// then inlines an immediate `Val` (an integer -> `i`-tag, an atom ->
/// `a`-tag) and only spills a compound `Val` (list / tuple / map / float) to a
/// `z=4` literal-table reference. A mandatory field (no default) is a bare `0`,
/// which beam_asm encodes as a `u`-tag `0` -- the one shape that is NOT a value.
enum Op {
    /// An `a`-tag atom (resolved), or the nil atom (index 0).
    Atom(Option<Atom>),
    /// An `i`-tag inline integer default value.
    Int(Term),
    /// A `z=4` literal-table default value (resolved).
    Literal { index: LiteralIndex, value: Term },
    /// A `z=1` list of operands.
    List(Vec<Op>),
    /// A `u`-tag value -- the `Absent` (mandatory, no default) field marker.
    Absent,
}

/// The magnitude that follows a compact-term tag byte.
///
/// `beamreader_read_tagged` produces the same split: a value small enough to
/// live in the tag byte's own bits, or a run of raw big-endian bytes that the
/// tag decides how to read.
enum Magnitude<'a> {
    /// A value carried by the tag byte's 4-bit or 11-bit short form.
    Word(u64),
    /// A multi-byte big-endian magnitude, at least two bytes wide.
    Bytes(&'a [u8]),
}

/// Read a raw magnitude as OTP's `unpack_varint` reads a `u`-tagged one.
///
/// OTP bounds the *raw* byte count by the word size and rejects a value whose
/// top bit is set, since `TAG_u` values are non-negative `SWord`s; both
/// rejections surface as `TAG_o`, which no caller accepts.
fn unsigned_word(bytes: &[u8]) -> Option<u64> {
    if bytes.len() > std::mem::size_of::<u64>() {
        return None;
    }
    let value = bytes
        .iter()
        .fold(0u64, |value, &byte| (value << 8) | u64::from(byte));
    (value <= i64::MAX as u64).then_some(value)
}

/// Apply an `i`-tagged magnitude's sign, when the result fits `i64`.
fn signed_word(negative: bool, magnitude: u64) -> Option<i64> {
    if negative {
        (magnitude <= i64::MIN.unsigned_abs()).then(|| (magnitude as i64).wrapping_neg())
    } else {
        (magnitude <= i64::MAX as u64).then_some(magnitude as i64)
    }
}

/// Turn an extended-length size prefix into a magnitude byte count.
fn extended_length(size: u64, operand_offset: usize) -> Result<usize, RecordChunkError> {
    if size > MAX_EXTENDED_LENGTH {
        return Err(RecordChunkError::IntegerOutOfRange(operand_offset));
    }
    usize::try_from(size + EXTENDED_LENGTH_BASE)
        .map_err(|_| RecordChunkError::IntegerOutOfRange(operand_offset))
}

/// A byte cursor over the compact-term operand encoding, carrying the atom and
/// literal tables so `a`/`z=4` operands resolve in one pass.
struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
    atoms: &'a [Atom],
    literals: &'a [Term],
}

impl<'a> Cursor<'a> {
    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn next_byte(&mut self) -> Result<u8, RecordChunkError> {
        let b = *self
            .bytes
            .get(self.pos)
            .ok_or(RecordChunkError::Truncated(self.pos))?;
        self.pos += 1;
        Ok(b)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], RecordChunkError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or(RecordChunkError::Truncated(self.pos))?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or(RecordChunkError::Truncated(self.pos))?;
        self.pos = end;
        Ok(slice)
    }

    fn read_u32(&mut self) -> Result<u32, RecordChunkError> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// Read the magnitude that follows an already-consumed tag byte.
    ///
    /// Mirrors `beamreader_read_tagged` (`erts/emulator/beam/beam_file.c`):
    /// the two short forms carry the value in the tag byte itself, and the
    /// multi-byte form yields raw big-endian bytes that each tag interprets
    /// its own way (unsigned for `u`, two's complement for `i`). Splitting the
    /// read from the interpretation is what keeps the `u` and `i` paths from
    /// drifting apart, exactly as OTP shares one reader between them.
    fn read_magnitude(&mut self, b: u8) -> Result<Magnitude<'a>, RecordChunkError> {
        // The caller has already consumed `b`; retain its byte position so
        // any error in the following magnitude names the complete operand.
        let operand_offset = self.pos.saturating_sub(1);
        if b & 0x08 == 0 {
            // 4-bit value in the high nibble.
            return Ok(Magnitude::Word((b >> 4) as u64));
        }
        if b & 0x10 == 0 {
            // 11-bit value: high 3 bits of b << 8 | next byte.
            let next = self.next_byte()?;
            return Ok(Magnitude::Word((((b & 0xE0) as u64) << 3) | next as u64));
        }
        let byte_len = self.read_magnitude_len(b, operand_offset)?;
        Ok(Magnitude::Bytes(self.take(byte_len)?))
    }

    /// Read the magnitude byte count a multi-byte tag byte announces.
    ///
    /// `n < 7` states the count inline. `n == 7` states it as another compact
    /// `u` operand, which OTP reads by recursing into
    /// `beamreader_read_tagged`; that prefix chain is attacker-controlled --
    /// every `0xf8` byte adds a level -- so this walks it iteratively. The
    /// nesting is not capped, only the bytes it consumes: a chain deeper than
    /// one level is rejected because every prefix past the first announces at
    /// least `EXTENDED_LENGTH_BASE` magnitude bytes, which no longer fit the
    /// word `unpack_varint` requires of a `u`-tagged size prefix.
    fn read_magnitude_len(
        &mut self,
        b: u8,
        operand_offset: usize,
    ) -> Result<usize, RecordChunkError> {
        let n = (b >> 5) as usize;
        if n < 7 {
            return Ok(n + 2);
        }
        // Walk down the size-prefix chain to the innermost tagged integer.
        let mut depth = 0usize;
        let mut size = loop {
            let start = self.pos;
            let lb = self.next_byte()?;
            if lb & 0b111 != 0 {
                // OTP: `LoadAssert(size_prefix.tag == TAG_u)`.
                return Err(RecordChunkError::UnexpectedTag {
                    tag: lb & 0b111,
                    offset: start,
                });
            }
            depth += 1;
            if lb & 0x08 == 0 {
                break (lb >> 4) as u64;
            }
            if lb & 0x10 == 0 {
                let next = self.next_byte()?;
                break (((lb & 0xE0) as u64) << 3) | next as u64;
            }
            if (lb >> 5) as usize != 7 {
                let bytes = self.take((lb >> 5) as usize + 2)?;
                break unsigned_word(bytes)
                    .ok_or(RecordChunkError::IntegerOutOfRange(operand_offset))?;
            }
        };
        // Unwind the chain outward: each enclosing prefix's own magnitude is
        // `size + 9` bytes wide and must itself fit an unsigned word.
        for _ in 1..depth {
            let bytes = self.take(extended_length(size, operand_offset)?)?;
            size =
                unsigned_word(bytes).ok_or(RecordChunkError::IntegerOutOfRange(operand_offset))?;
        }
        extended_length(size, operand_offset)
    }

    /// Decode the unsigned integer following a `u`-tagged tag byte.
    fn decode_int(&mut self, b: u8) -> Result<u64, RecordChunkError> {
        let operand_offset = self.pos.saturating_sub(1);
        match self.read_magnitude(b)? {
            Magnitude::Word(value) => Ok(value),
            // OTP turns a `u` magnitude that does not fit a word into `TAG_o`,
            // which every caller rejects (`beamreader_read_tagged`). Note that
            // it bounds the raw byte count, not the significant one: leading
            // zero bytes do not buy an operand extra width.
            Magnitude::Bytes(bytes) => {
                unsigned_word(bytes).ok_or(RecordChunkError::IntegerOutOfRange(operand_offset))
            }
        }
    }

    /// Decode one compact-term operand.
    fn decode_operand(&mut self) -> Result<Op, RecordChunkError> {
        self.decode_operand_allowing_list(true)
    }

    fn decode_operand_allowing_list(&mut self, allow_list: bool) -> Result<Op, RecordChunkError> {
        let start = self.pos;
        let b = self.next_byte()?;
        let tag = b & 0b111;
        match tag {
            // z: extended tags.
            7 => {
                if b & 0x08 != 0 {
                    return Err(RecordChunkError::UnexpectedTag { tag, offset: start });
                }
                let sub = b >> 4;
                match sub {
                    // z=1: list -- nested `u` count then that many operands.
                    1 => {
                        if !allow_list {
                            return Err(RecordChunkError::UnexpectedTag {
                                tag: sub,
                                offset: start,
                            });
                        }
                        let count_offset = self.pos;
                        let count = usize::try_from(self.decode_nested_u()?)
                            .map_err(|_| RecordChunkError::IntegerOutOfRange(count_offset))?;
                        // Every operand consumes at least one byte. Checking the
                        // count before reserving keeps malformed input from
                        // turning a tiny chunk into an enormous allocation.
                        if count > self.remaining() {
                            return Err(RecordChunkError::Truncated(self.pos));
                        }
                        let mut items = Vec::with_capacity(count);
                        for _ in 0..count {
                            // The Recs grammar has exactly one list: the flat
                            // field/default sequence. Compound defaults live
                            // in LitT, so rejecting nested lists also bounds
                            // parser recursion on malformed input.
                            items.push(self.decode_operand_allowing_list(false)?);
                        }
                        Ok(Op::List(items))
                    }
                    // z=4: literal index resolved against the LitT table.
                    4 => {
                        let index = self.decode_nested_u()?;
                        let table_index = usize::try_from(index)
                            .map_err(|_| RecordChunkError::LiteralOutOfRange(index))?;
                        let term = self
                            .literals
                            .get(table_index)
                            .cloned()
                            .ok_or(RecordChunkError::LiteralOutOfRange(index))?;
                        let index = u32::try_from(index)
                            .map(LiteralIndex::new)
                            .map_err(|_| RecordChunkError::LiteralOutOfRange(index))?;
                        Ok(Op::Literal { index, value: term })
                    }
                    other => Err(RecordChunkError::UnexpectedTag {
                        tag: other,
                        offset: start,
                    }),
                }
            }
            // a: atom-table reference (a field name, or an atom-valued default).
            2 => {
                let index = self.decode_int(b)?;
                if index == 0 {
                    return Ok(Op::Atom(None));
                }
                let atom = self
                    .atoms
                    .get(
                        usize::try_from(index - 1)
                            .map_err(|_| RecordChunkError::AtomOutOfRange(index))?,
                    )
                    .cloned()
                    .ok_or(RecordChunkError::AtomOutOfRange(index))?;
                Ok(Op::Atom(Some(atom)))
            }
            // u (0): the `Absent` (mandatory-field) marker.
            0 => {
                if self.decode_int(b)? == 0 {
                    Ok(Op::Absent)
                } else {
                    Err(RecordChunkError::Malformed(start))
                }
            }
            // i (1): an inline signed integer default value.
            1 => Ok(Op::Int(self.decode_signed_term(b)?)),
            // x / y / f / h: never appear in a `"Recs"` chunk operand position.
            other => Err(RecordChunkError::UnexpectedTag {
                tag: other,
                offset: start,
            }),
        }
    }

    /// Decode an `i`-tag signed integer as ETF. The 4-bit and 11-bit forms are
    /// always non-negative; a multi-byte value is two's-complement. Values
    /// wider than `i64` remain arbitrary-precision ETF integers.
    fn decode_signed_term(&mut self, b: u8) -> Result<Term, RecordChunkError> {
        let operand_offset = self.pos.saturating_sub(1);
        let bytes = match self.read_magnitude(b)? {
            // Both short forms hold a non-negative value; OTP sign-extends
            // only the multi-byte form.
            Magnitude::Word(value) => return Ok(int_to_etf(value as i64)),
            Magnitude::Bytes(bytes) => bytes,
        };
        let negative = (bytes[0] & 0x80) != 0;
        let magnitude = if negative {
            twos_complement_magnitude_be(bytes)
        } else {
            bytes.to_vec()
        };
        // `beamreader_read_tagged` returns a fixnum outright when the raw
        // magnitude fits a word and sign-extends into the small range, and
        // only the remainder reaches `marshal_integer`. Mirror that split:
        // the normalization check below is a bignum-path check in OTP, so a
        // non-normalized encoding of a fixnum stays acceptable.
        let word = if bytes.len() <= std::mem::size_of::<u64>() {
            be_magnitude_to_u64(&magnitude).and_then(|value| signed_word(negative, value))
        } else {
            None
        };
        if let Some(value) = word
            && (MIN_SMALL..=MAX_SMALL).contains(&value)
        {
            return Ok(int_to_etf(value));
        }
        // `marshal_integer` cuts away one leading zero byte -- the sign byte a
        // positive magnitude needs -- and treats a second one as corruption:
        // "Number's not normalized; the file is most likely corrupt".
        if magnitude.len() >= 2 && magnitude[0] == 0 && magnitude[1] == 0 {
            return Err(RecordChunkError::NotNormalized(operand_offset));
        }
        if let Some(value) = word {
            return Ok(int_to_etf(value));
        }
        Ok(Term::BigInt(erly_etf::BigInt {
            sign: if negative {
                erly_etf::Sign::Negative
            } else {
                erly_etf::Sign::Positive
            },
            digits: be_magnitude_to_le_digits(&magnitude),
        }))
    }

    /// Decode a nested `u`-tagged count (used by the list / literal extended
    /// tags). The following byte must carry the `u` tag.
    fn decode_nested_u(&mut self) -> Result<u64, RecordChunkError> {
        let start = self.pos;
        let b = self.next_byte()?;
        if b & 0b111 != 0 {
            return Err(RecordChunkError::UnexpectedTag {
                tag: b & 0b111,
                offset: start,
            });
        }
        self.decode_int(b)
    }
}

/// Build the `erly_etf::Term` for an inline integer default value, choosing
/// the same wire-canonical variant the literal path would (unsigned byte ->
/// `SmallInteger`, `i32` range -> `Integer`, else `BigInt`).
fn int_to_etf(n: i64) -> Term {
    if (0..=255).contains(&n) {
        Term::SmallInteger(n as u8)
    } else if let Ok(v) = i32::try_from(n) {
        Term::Integer(v)
    } else {
        let sign = if n < 0 {
            erly_etf::Sign::Negative
        } else {
            erly_etf::Sign::Positive
        };
        let mut mag = n.unsigned_abs();
        let mut digits = Vec::new();
        while mag > 0 {
            digits.push((mag & 0xff) as u8);
            mag >>= 8;
        }
        Term::BigInt(erly_etf::BigInt { sign, digits })
    }
}

fn be_magnitude_to_u64(bytes: &[u8]) -> Option<u64> {
    let first = bytes
        .iter()
        .position(|&byte| byte != 0)
        .unwrap_or(bytes.len());
    let significant = &bytes[first..];
    if significant.len() > std::mem::size_of::<u64>() {
        return None;
    }
    Some(
        significant
            .iter()
            .fold(0, |value, &byte| (value << 8) | u64::from(byte)),
    )
}

fn be_magnitude_to_le_digits(bytes: &[u8]) -> Vec<u8> {
    let mut digits: Vec<_> = bytes.iter().rev().copied().collect();
    while digits.last() == Some(&0) {
        digits.pop();
    }
    digits
}

fn twos_complement_magnitude_be(bytes: &[u8]) -> Vec<u8> {
    let mut magnitude: Vec<_> = bytes.iter().map(|byte| !byte).collect();
    for byte in magnitude.iter_mut().rev() {
        let (next, carry) = byte.overflowing_add(1);
        *byte = next;
        if !carry {
            break;
        }
    }
    magnitude
}

/// Decode the `"Recs"` chunk into native-record definitions.
///
/// `atoms` is the module atom table (0-based; wire index `i` -> `atoms[i-1]`)
/// and `literals` is the `LitT` literal table (0-based). Returns the decoded
/// definitions in chunk order.
///
/// # Errors
///
/// Returns [`RecordChunkError`] when the header, instruction shape, operand
/// encoding, table references, declared counts, or chunk length are invalid.
pub fn decode_recs_chunk(
    bytes: &[u8],
    atoms: &[Atom],
    literals: &[Term],
) -> Result<Vec<RawRecordDef>, RecordChunkError> {
    let mut cur = Cursor {
        bytes,
        pos: 0,
        atoms,
        literals,
    };

    // Header: version, record count, field count (each big-endian u32).
    let version = cur.read_u32()?;
    if version != RECORD_CHUNK_VERSION {
        return Err(RecordChunkError::UnsupportedVersion(version));
    }
    let num_items = cur.read_u32()?;
    let num_fields = cur.read_u32()?;

    let num_items =
        usize::try_from(num_items).map_err(|_| RecordChunkError::IntegerOutOfRange(cur.pos))?;
    // An encoded definition contains an opcode and three operands, so four
    // bytes is a conservative lower bound. Validate before reserving.
    if num_items > cur.remaining() / 4 {
        return Err(RecordChunkError::Truncated(cur.pos));
    }

    let mut defs = Vec::with_capacity(num_items);
    let mut decoded_fields = 0usize;
    for _ in 0..num_items {
        let start = cur.pos;
        // Each record is one beam-encoded `call_last/3` instruction: a single
        // opcode byte then three operands (Name, IsExported, field list).
        let opcode = cur.next_byte()?;
        if opcode != RECORD_DEFINITION_OPCODE {
            return Err(RecordChunkError::UnexpectedOpcode {
                opcode,
                offset: start,
            });
        }
        let name = match cur.decode_operand()? {
            Op::Atom(Some(a)) => a,
            _ => return Err(RecordChunkError::Malformed(start)),
        };
        let is_exported = match cur.decode_operand()? {
            Op::Atom(Some(a)) if a.as_str() == "true" => true,
            Op::Atom(Some(a)) if a.as_str() == "false" => false,
            _ => return Err(RecordChunkError::Malformed(start)),
        };
        let items = match cur.decode_operand()? {
            Op::List(items) => items,
            _ => return Err(RecordChunkError::Malformed(start)),
        };

        // The list alternates [FieldName, Default | Absent, ...].
        if items.len() % 2 != 0 {
            return Err(RecordChunkError::Malformed(start));
        }
        let mut fields = Vec::with_capacity(items.len() / 2);
        let mut it = items.into_iter();
        while let (Some(key), Some(val)) = (it.next(), it.next()) {
            let field_name = match key {
                Op::Atom(Some(a)) => a,
                _ => return Err(RecordChunkError::Malformed(start)),
            };
            let default = match val {
                // A compound default spilled to the literal table.
                Op::Literal { index, value } => Some(RawRecordDefault::Literal { index, value }),
                // An inline integer default (`{literal, N}` with N a small int).
                Op::Int(term) => Some(RawRecordDefault::Inline(term)),
                // An inline atom default (`{literal, some_atom}`).
                Op::Atom(Some(a)) => Some(RawRecordDefault::Inline(Term::Atom(a))),
                // The nil atom (a-tag 0) is the empty list `[]`.
                Op::Atom(None) => Some(RawRecordDefault::Inline(Term::Nil)),
                // A bare `0` (`u`-tag) marks a mandatory field (no default).
                Op::Absent => None,
                Op::List(_) => return Err(RecordChunkError::Malformed(start)),
            };
            fields.push(RawRecordField {
                name: field_name,
                default,
            });
        }

        decoded_fields = decoded_fields
            .checked_add(fields.len())
            .ok_or(RecordChunkError::IntegerOutOfRange(start))?;

        defs.push(RawRecordDef {
            name,
            is_exported,
            fields,
        });
    }

    if decoded_fields != num_fields as usize {
        return Err(RecordChunkError::FieldCountMismatch {
            declared: num_fields,
            decoded: decoded_fields,
        });
    }
    if cur.remaining() != 0 {
        return Err(RecordChunkError::TrailingData(cur.pos));
    }

    Ok(defs)
}

#[cfg(test)]
mod tests {
    use std::str::FromStr as _;

    use super::*;

    fn atoms() -> Vec<Atom> {
        ["sample", "false", "maybe", "field"]
            .into_iter()
            .map(|name| Atom::from_str(name).expect("test atom is valid"))
            .collect()
    }

    fn chunk_header(version: u32, records: u32, fields: u32) -> Vec<u8> {
        [version, records, fields]
            .into_iter()
            .flat_map(u32::to_be_bytes)
            .collect()
    }

    fn one_empty_record() -> Vec<u8> {
        let mut bytes = chunk_header(RECORD_CHUNK_VERSION, 1, 0);
        // call_last/3, sample, false, []
        bytes.extend([RECORD_DEFINITION_OPCODE, 0x12, 0x22, 0x17, 0x00]);
        bytes
    }

    #[test]
    fn decodes_the_minimal_otp_record_shape() {
        let defs = decode_recs_chunk(&one_empty_record(), &atoms(), &[])
            .expect("well-formed chunk must decode");

        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].name.as_str(), "sample");
        assert!(!defs[0].is_exported);
        assert!(defs[0].fields.is_empty());
    }

    #[test]
    fn rejects_record_count_that_cannot_fit_in_the_chunk() {
        let bytes = chunk_header(RECORD_CHUNK_VERSION, u32::MAX, 0);
        let error = decode_recs_chunk(&bytes, &atoms(), &[])
            .expect_err("impossible count must fail before allocation");

        assert!(matches!(error, RecordChunkError::Truncated(12)));
    }

    #[test]
    fn rejects_unknown_version_and_opcode() {
        let version_error = decode_recs_chunk(&chunk_header(1, 0, 0), &atoms(), &[])
            .expect_err("unknown version must fail");
        assert!(matches!(
            version_error,
            RecordChunkError::UnsupportedVersion(1)
        ));

        let mut bytes = one_empty_record();
        bytes[12] = 6;
        let opcode_error =
            decode_recs_chunk(&bytes, &atoms(), &[]).expect_err("unexpected opcode must fail");
        assert!(matches!(
            opcode_error,
            RecordChunkError::UnexpectedOpcode {
                opcode: 6,
                offset: 12
            }
        ));
    }

    #[test]
    fn rejects_non_boolean_export_marker() {
        let mut bytes = one_empty_record();
        bytes[14] = 0x32; // atom-table index 3: maybe
        let error = decode_recs_chunk(&bytes, &atoms(), &[])
            .expect_err("export marker must be true or false");

        assert!(matches!(error, RecordChunkError::Malformed(12)));
    }

    #[test]
    fn rejects_nonzero_unsigned_field_marker() {
        let mut bytes = chunk_header(RECORD_CHUNK_VERSION, 1, 1);
        // call_last/3, sample, false, [field, u-tagged 1]
        bytes.extend([RECORD_DEFINITION_OPCODE, 0x12, 0x22, 0x17, 0x20, 0x42, 0x10]);
        let error = decode_recs_chunk(&bytes, &atoms(), &[])
            .expect_err("only u-tagged zero denotes an absent default");

        assert!(matches!(error, RecordChunkError::Malformed(_)));
    }

    #[test]
    fn decodes_inline_integer_defaults_wider_than_i64() {
        let mut bytes = chunk_header(RECORD_CHUNK_VERSION, 1, 1);
        // call_last/3, sample, false, [field, 2^64]. OTP keeps integer
        // defaults below 2^128 in the compact i-tag rather than LitT.
        bytes.extend([
            RECORD_DEFINITION_OPCODE,
            0x12,
            0x22,
            0x17,
            0x20,
            0x42,
            0xf9,
            0x00,
            0x01,
            0x00,
            0x00,
            0x00,
            0x00,
            0x00,
            0x00,
            0x00,
            0x00,
        ]);
        let defs = decode_recs_chunk(&bytes, &atoms(), &[])
            .expect("large inline integer default must decode");

        let Some(RawRecordDefault::Inline(Term::BigInt(value))) = &defs[0].fields[0].default else {
            panic!("2^64 default must remain a BigInt");
        };
        assert_eq!(value.sign, erly_etf::Sign::Positive);
        assert_eq!(value.digits, [0, 0, 0, 0, 0, 0, 0, 0, 1]);
    }

    #[test]
    fn retains_exact_literal_indices_for_equal_record_defaults() {
        let mut bytes = chunk_header(RECORD_CHUNK_VERSION, 1, 2);
        // call_last/3, sample, false,
        // [field, {literal, LitT[0]}, field, {literal, LitT[1]}].
        bytes.extend([
            RECORD_DEFINITION_OPCODE,
            0x12,
            0x22,
            0x17,
            0x40,
            0x42,
            0x47,
            0x00,
            0x42,
            0x47,
            0x10,
        ]);
        let equal = Term::SmallInteger(41);
        let defs = decode_recs_chunk(&bytes, &atoms(), &[equal.clone(), equal])
            .expect("equal literal values at distinct indices must decode");

        let Some(RawRecordDefault::Literal { index: first, .. }) = &defs[0].fields[0].default
        else {
            panic!("first default must retain its literal index");
        };
        let Some(RawRecordDefault::Literal { index: second, .. }) = &defs[0].fields[1].default
        else {
            panic!("second default must retain its literal index");
        };
        assert_eq!(first.get(), 0);
        assert_eq!(second.get(), 1);
    }

    #[test]
    fn out_of_range_unsigned_integer_reports_its_operand_offset() {
        // u-tag, extended length 9, followed by a nine-byte nonzero
        // magnitude. The cursor has consumed the entire magnitude when it
        // discovers that it cannot fit in u64, but the diagnostic must still
        // identify the operand's first byte.
        let bytes = [0xf8, 0x00, 1, 1, 1, 1, 1, 1, 1, 1, 1];
        let mut cursor = Cursor {
            bytes: &bytes,
            pos: 0,
            atoms: &[],
            literals: &[],
        };

        assert!(matches!(
            cursor.decode_operand(),
            Err(RecordChunkError::IntegerOutOfRange(0))
        ));
    }

    fn cursor(bytes: &[u8]) -> Cursor<'_> {
        Cursor {
            bytes,
            pos: 0,
            atoms: &[],
            literals: &[],
        }
    }

    #[test]
    fn unsigned_operands_are_bounded_by_their_raw_byte_count() {
        // Eight magnitude bytes are the widest `unpack_varint` accepts, and a
        // ninth is rejected however many of them are zero. Confirmed against
        // the pinned OTP by patching this list-count operand into
        // `native_records.beam`: eight bytes load, nine give `{error,badfile}`.
        assert!(matches!(
            cursor(&[0xd8, 0, 0, 0, 0, 0, 0, 0, 0]).decode_operand(),
            Ok(Op::Absent)
        ));
        assert!(matches!(
            cursor(&[0xf8, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 4]).decode_operand(),
            Err(RecordChunkError::IntegerOutOfRange(0))
        ));
    }

    #[test]
    fn accepts_a_non_normalized_integer_default_that_fits_a_fixnum() {
        // `beamreader_read_tagged` returns a fixnum before `marshal_integer`
        // ever runs, so OTP never applies its normalization check here. The
        // pinned OTP loads `native_records.beam` with this exact encoding
        // spliced in place of the 11-bit `42`.
        let mut cursor = cursor(&[0x39, 0x00, 0x00, 42]);
        assert!(matches!(
            cursor.decode_operand(),
            Ok(Op::Int(Term::SmallInteger(42)))
        ));
    }

    #[test]
    fn rejects_a_non_normalized_integer_default_that_does_not() {
        // Nine magnitude bytes cannot be a fixnum, so `marshal_integer` runs
        // and finds a second leading zero: "Number's not normalized; the file
        // is most likely corrupt". The pinned OTP answers `{error,badfile}`
        // for the same bytes.
        let mut cursor = cursor(&[0xf9, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 42]);
        assert!(matches!(
            cursor.decode_operand(),
            Err(RecordChunkError::NotNormalized(0))
        ));
    }

    #[test]
    fn walks_an_extended_length_prefix_chain_without_recursing() {
        // OTP reads a size prefix by recursing into `beamreader_read_tagged`,
        // and every `0xf8` byte adds a level. A chain long enough to exhaust a
        // native stack must still produce a typed error.
        let deep = vec![0xf8u8; 200_000];
        assert!(matches!(
            cursor(&deep).decode_operand(),
            Err(RecordChunkError::Truncated(200_000))
        ));

        // A prefix that is itself extended announces at least nine bytes of
        // its own, which no longer fit the word a `u` size prefix must be.
        assert!(matches!(
            cursor(&[0xf8, 0xf8, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0]).decode_operand(),
            Err(RecordChunkError::IntegerOutOfRange(0))
        ));

        // OTP: `LoadAssert(size_prefix.tag == TAG_u)`. The offset names the
        // prefix byte that carries the wrong tag.
        assert!(matches!(
            cursor(&[0xf8, 0x01]).decode_operand(),
            Err(RecordChunkError::UnexpectedTag { tag: 1, offset: 1 })
        ));
    }

    #[test]
    fn rejects_nested_lists_without_recursing() {
        let mut bytes = chunk_header(RECORD_CHUNK_VERSION, 1, 1);
        // call_last/3, sample, false, [field, []]. Compound defaults are LitT
        // references; a nested compact list is not part of the Recs grammar.
        bytes.extend([
            RECORD_DEFINITION_OPCODE,
            0x12,
            0x22,
            0x17,
            0x20,
            0x42,
            0x17,
            0x00,
        ]);
        let error = decode_recs_chunk(&bytes, &atoms(), &[])
            .expect_err("nested compact lists must be rejected");

        assert!(matches!(
            error,
            RecordChunkError::UnexpectedTag { tag: 1, offset: 18 }
        ));
    }

    #[test]
    fn verifies_header_field_count_and_end_of_chunk() {
        let mut wrong_fields = one_empty_record();
        wrong_fields[11] = 1;
        let field_error = decode_recs_chunk(&wrong_fields, &atoms(), &[])
            .expect_err("field count mismatch must fail");
        assert!(matches!(
            field_error,
            RecordChunkError::FieldCountMismatch {
                declared: 1,
                decoded: 0
            }
        ));

        let mut trailing = one_empty_record();
        trailing.push(0);
        let trailing_error =
            decode_recs_chunk(&trailing, &atoms(), &[]).expect_err("trailing data must fail");
        assert!(matches!(trailing_error, RecordChunkError::TrailingData(17)));
    }
}
