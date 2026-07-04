//! Native-record definition decoding -- the `"Recs"` chunk (OTP 29 typed
//! records, opcodes 186-191).
//!
//! # What this is
//!
//! OTP 29 stores each module's native-record *definitions* in a dedicated
//! `"Recs"` beam chunk (`lib/compiler/src/beam_asm.erl` `build_record_chunk`).
//! The chunk header is three big-endian `u32`s -- a version word, the record
//! count, and the total field count -- followed by one *beam-encoded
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
//! mirrors the *minimal* subset of the compact-term reader the `"Recs"` chunk
//! actually uses: the `u`/`i`/`a` primary tags plus the `z=1` (list) and `z=4`
//! (literal) extended tags. It is deliberately tiny and self-contained; the
//! authoritative decoder for the `Code` chunk stays in `erly-beam-disasm`.
//!
//! The decoded defaults are returned as raw `erly_etf::Term` literals; the
//! `erly_etf::Term -> dreamvm_term::Term` conversion (and the registry
//! registration) happens one layer up in `dreamvm-ir`, which already owns that
//! conversion for the literal table.

use erly_etf::Term;
use erly_symbols::Atom;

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
    pub default: Option<Term>,
}

/// A malformed `"Recs"` chunk.
#[derive(Debug, thiserror::Error)]
pub enum RecordChunkError {
    /// The chunk ended before a complete structure could be read.
    #[error("truncated Recs chunk at offset {0}")]
    Truncated(usize),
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
    /// The record-defining instruction was not the expected shape.
    #[error("Recs chunk: malformed record definition at offset {0}")]
    Malformed(usize),
}

/// One decoded compact-term operand -- only the shapes the `"Recs"` chunk uses.
///
/// A field default is emitted by the compiler as `{literal, Val}`; beam_asm
/// then INLINES an immediate `Val` (a small integer -> `i`-tag, an atom ->
/// `a`-tag) and only spills a compound `Val` (list / tuple / map / float) to a
/// `z=4` literal-table reference. A mandatory field (no default) is a bare `0`,
/// which beam_asm encodes as a `u`-tag `0` -- the one shape that is NOT a value.
enum Op {
    /// An `a`-tag atom (resolved), or the nil atom (index 0).
    Atom(Option<Atom>),
    /// An `i`-tag inline integer default value.
    Int(i64),
    /// A `z=4` literal-table default value (resolved).
    Literal(Term),
    /// A `z=1` list of operands.
    List(Vec<Op>),
    /// A `u`-tag value -- the `Absent` (mandatory, no default) field marker.
    Absent,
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

    /// Decode the integer magnitude following a tag byte. Mirrors
    /// `erly-beam-disasm`'s `decode_int` (only the unsigned/`u64`-fitting range
    /// -- record field counts and table indices never spill past `u64`).
    fn decode_int(&mut self, b: u8) -> Result<u64, RecordChunkError> {
        if b & 0x08 == 0 {
            // 4-bit value in the high nibble.
            return Ok((b >> 4) as u64);
        }
        if b & 0x10 == 0 {
            // 11-bit value: high 3 bits of b << 8 | next byte.
            let next = self.next_byte()?;
            return Ok((((b & 0xE0) as u64) << 3) | next as u64);
        }
        // Multi-byte magnitude.
        let n = (b >> 5) as usize;
        let byte_len = if n < 7 {
            n + 2
        } else {
            let start = self.pos;
            let lb = self.next_byte()?;
            if lb & 0b111 != 0 {
                return Err(RecordChunkError::UnexpectedTag {
                    tag: lb & 0b111,
                    offset: start,
                });
            }
            (self.decode_int(lb)? as usize)
                .checked_add(9)
                .ok_or(RecordChunkError::Truncated(self.pos))?
        };
        let value_bytes = self.take(byte_len)?;
        let mut acc: u64 = 0;
        for &byte in value_bytes {
            acc = acc
                .checked_shl(8)
                .and_then(|v| v.checked_add(byte as u64))
                .ok_or(RecordChunkError::Truncated(self.pos))?;
        }
        Ok(acc)
    }

    /// Decode one compact-term operand.
    fn decode_operand(&mut self) -> Result<Op, RecordChunkError> {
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
                        let count = self.decode_nested_u()?;
                        let mut items = Vec::with_capacity(count.min(1024) as usize);
                        for _ in 0..count {
                            items.push(self.decode_operand()?);
                        }
                        Ok(Op::List(items))
                    }
                    // z=4: literal index resolved against the LitT table.
                    4 => {
                        let index = self.decode_nested_u()?;
                        let term = self
                            .literals
                            .get(index as usize)
                            .cloned()
                            .ok_or(RecordChunkError::LiteralOutOfRange(index))?;
                        Ok(Op::Literal(term))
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
                    .get((index - 1) as usize)
                    .cloned()
                    .ok_or(RecordChunkError::AtomOutOfRange(index))?;
                Ok(Op::Atom(Some(atom)))
            }
            // u (0): the `Absent` (mandatory-field) marker.
            0 => {
                self.decode_int(b)?;
                Ok(Op::Absent)
            }
            // i (1): an inline signed integer default value.
            1 => Ok(Op::Int(self.decode_signed_int(b)?)),
            // x / y / f / h: never appear in a `"Recs"` chunk operand position.
            other => Err(RecordChunkError::UnexpectedTag {
                tag: other,
                offset: start,
            }),
        }
    }

    /// Decode an `i`-tag signed integer magnitude. The 4-bit and 11-bit inline
    /// forms are always non-negative; a multi-byte magnitude is two's-complement
    /// (the high bit of the first value byte is the sign), mirroring
    /// `erly-beam-disasm`'s `decode_int` `i`-tag handling.
    fn decode_signed_int(&mut self, b: u8) -> Result<i64, RecordChunkError> {
        if b & 0x08 == 0 {
            return Ok((b >> 4) as i64);
        }
        if b & 0x10 == 0 {
            let next = self.next_byte()?;
            return Ok(((((b & 0xE0) as u64) << 3) | next as u64) as i64);
        }
        // Multi-byte, two's-complement.
        let n = (b >> 5) as usize;
        let byte_len = if n < 7 {
            n + 2
        } else {
            let start = self.pos;
            let lb = self.next_byte()?;
            if lb & 0b111 != 0 {
                return Err(RecordChunkError::UnexpectedTag {
                    tag: lb & 0b111,
                    offset: start,
                });
            }
            (self.decode_int(lb)? as usize)
                .checked_add(9)
                .ok_or(RecordChunkError::Truncated(self.pos))?
        };
        let bytes = self.take(byte_len)?;
        let negative = (bytes[0] & 0x80) != 0;
        let mut acc: i128 = if negative { -1 } else { 0 };
        for &byte in bytes {
            acc = (acc << 8) | byte as i128;
        }
        i64::try_from(acc).map_err(|_| RecordChunkError::Truncated(self.pos))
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

/// Decode the `"Recs"` chunk into native-record definitions.
///
/// `atoms` is the module atom table (0-based; wire index `i` -> `atoms[i-1]`)
/// and `literals` is the `LitT` literal table (0-based). Returns the decoded
/// definitions in chunk order.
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

    // Header: version, record count, field count (each big-endian u32). The
    // version and field-count words are informational for the decoder.
    let _version = cur.read_u32()?;
    let num_items = cur.read_u32()?;
    let _num_fields = cur.read_u32()?;

    let mut defs = Vec::with_capacity(num_items as usize);
    for _ in 0..num_items {
        let start = cur.pos;
        // Each record is one beam-encoded `call_last/3` instruction: a single
        // opcode byte then three operands (Name, IsExported, field list).
        let _opcode = cur.next_byte()?;
        let name = match cur.decode_operand()? {
            Op::Atom(Some(a)) => a,
            _ => return Err(RecordChunkError::Malformed(start)),
        };
        let is_exported = match cur.decode_operand()? {
            Op::Atom(Some(a)) => a.as_str() == "true",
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
                Op::Literal(term) => Some(term),
                // An inline integer default (`{literal, N}` with N a small int).
                Op::Int(n) => Some(int_to_etf(n)),
                // An inline atom default (`{literal, some_atom}`).
                Op::Atom(Some(a)) => Some(Term::Atom(a)),
                // The nil atom (a-tag 0) is the empty list `[]`.
                Op::Atom(None) => Some(Term::Nil),
                // A bare `0` (`u`-tag) marks a mandatory field (no default).
                Op::Absent => None,
                Op::List(_) => return Err(RecordChunkError::Malformed(start)),
            };
            fields.push(RawRecordField {
                name: field_name,
                default,
            });
        }

        defs.push(RawRecordDef {
            name,
            is_exported,
            fields,
        });
    }

    Ok(defs)
}
