//! OTP 29 `"Recs"` native-record metadata chunk decoder.
//!
//! Layout (`beam_asm` / `beam_file.c`):
//! - 12-byte big-endian header: `<<Version:32, RecordCount:32, TotalFieldCount:32>>`
//!   (`Version == 0`).
//! - `RecordCount` entries, each starting with compact opcode `5`, record name
//!   atom (`TAG_a`, non-nil, unique across the chunk), boolean `is_exported`
//!   atom (`true` | `false`), and a `z=1` (`0x17`) compact list of `2 * N`
//!   alternating `(field_name_atom, default_value)` operands.
//! - Sum of field counts must equal `TotalFieldCount`, with zero trailing bytes.

use std::collections::HashSet;
use std::fmt;

use erly_etf::{BigInt, Sign, Term};
use erly_symbols::Atom;

use crate::error::BeamError;

/// One OTP 29 native-record definition decoded from the `"Recs"` chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeRecordDef {
    /// Record name atom.
    pub name: Atom,
    /// Whether the record is exported (`-export_record`).
    pub is_exported: bool,
    /// Fields in declaration order.
    pub fields: Vec<NativeRecordField>,
}

/// One field in a [`NativeRecordDef`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeRecordField {
    /// Field name atom.
    pub name: Atom,
    /// Default field value (`None` when declared without a default).
    pub default: Option<NativeRecordDefault>,
}

/// Default value carried by a [`NativeRecordField`] in a `"Recs"` chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeRecordDefault {
    /// Inline immediate default (`[]`, atom, or integer).
    Inline(Term),
    /// Reference into the module's `LitT` table (`(0-based index, literal)`).
    Literal {
        /// 0-based index into `LitT`.
        index: u32,
        /// Resolved literal term.
        term: Term,
    },
}

/// Structural validation failure in a `"Recs"` chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecsChunkError {
    /// Static human-readable failure reason.
    pub detail: &'static str,
}

impl fmt::Display for RecsChunkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.detail)
    }
}

impl std::error::Error for RecsChunkError {}

fn err(detail: &'static str) -> BeamError {
    BeamError::RecsChunk(RecsChunkError { detail })
}

/// Decode and validate an OTP 29 `"Recs"` chunk payload against the module's
/// pre-decoded `atoms` and `literals` tables.
pub fn decode_recs_chunk(
    data: &[u8],
    atoms: &[Atom],
    literals: &[Term],
) -> Result<Vec<NativeRecordDef>, BeamError> {
    let word = |at: usize| u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]);
    if data.len() < 12 {
        return Err(err("truncated Recs header"));
    }
    if word(0) != 0 {
        return Err(err("unsupported Recs version"));
    }
    let record_count = word(4) as usize;
    let declared_fields = word(8) as usize;

    let mut cur = RecsCursor {
        bytes: data,
        pos: 12,
        atoms,
        literals,
    };
    let mut records: Vec<NativeRecordDef> = Vec::with_capacity(record_count.min(data.len() / 4));
    let mut seen_records: HashSet<&str> = HashSet::new();
    let mut total_fields = 0usize;

    for _ in 0..record_count {
        if cur.next_byte()? != 5 {
            return Err(err("expected opcode 5 in Recs"));
        }
        let Some(name_atom) = cur.read_atom()? else {
            return Err(err("record name cannot be nil"));
        };
        if !seen_records.insert(name_atom.as_str()) {
            return Err(err("duplicate record in Recs"));
        }
        let is_exported = match cur.read_atom()?.map(Atom::as_str) {
            Some("true") => true,
            Some("false") => false,
            _ => return Err(err("expected boolean export atom")),
        };
        if cur.next_byte()? != 0x17 {
            return Err(err("expected z=1 list in Recs"));
        }
        let list_len = usize::try_from(cur.decode_nested_u()?)
            .map_err(|_| err("invalid field list in Recs"))?;
        if !list_len.is_multiple_of(2) || list_len > cur.remaining() {
            return Err(err("invalid field list in Recs"));
        }
        let field_count = list_len / 2;
        // Reject a cumulative count past the declared total before
        // reserving and materializing this record's fields.
        let new_total = total_fields
            .checked_add(field_count)
            .ok_or_else(|| err("Recs field count or trailing bytes mismatch"))?;
        if new_total > declared_fields {
            return Err(err("Recs field count or trailing bytes mismatch"));
        }
        total_fields = new_total;
        let mut fields: Vec<NativeRecordField> = Vec::with_capacity(field_count);
        let mut seen_fields: HashSet<&str> = HashSet::with_capacity(field_count);
        for _ in 0..field_count {
            let Some(field_atom) = cur.read_atom()? else {
                return Err(err("field name cannot be nil"));
            };
            if !seen_fields.insert(field_atom.as_str()) {
                return Err(err("duplicate field in Recs"));
            }
            let default = cur.decode_default_val()?;
            fields.push(NativeRecordField {
                name: field_atom.clone(),
                default,
            });
        }
        records.push(NativeRecordDef {
            name: name_atom.clone(),
            is_exported,
            fields,
        });
    }

    if total_fields != declared_fields || cur.pos != data.len() {
        return Err(err("Recs field count or trailing bytes mismatch"));
    }
    Ok(records)
}

struct RecsCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
    atoms: &'a [Atom],
    literals: &'a [Term],
}

impl<'a> RecsCursor<'a> {
    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn next_byte(&mut self) -> Result<u8, BeamError> {
        let b = *self
            .bytes
            .get(self.pos)
            .ok_or_else(|| err("truncated Recs"))?;
        self.pos += 1;
        Ok(b)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], BeamError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| err("truncated Recs"))?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or_else(|| err("truncated Recs"))?;
        self.pos = end;
        Ok(slice)
    }

    fn read_u_or_bytes(&mut self, b: u8) -> Result<(Option<u64>, &'a [u8]), BeamError> {
        if (b & 0x08) == 0 {
            return Ok((Some((b >> 4) as u64), &[]));
        }
        if (b & 0x10) == 0 {
            let next = self.next_byte()?;
            return Ok((Some((((b & 0xE0) as u64) << 3) | (next as u64)), &[]));
        }
        let n = (b >> 5) as usize;
        let len = if n < 7 {
            n + 2
        } else {
            let ext = self.decode_nested_u()?;
            usize::try_from(ext.saturating_add(9)).map_err(|_| err("extended length overflow"))?
        };
        Ok((None, self.take(len)?))
    }

    fn decode_u(&mut self, b: u8) -> Result<u64, BeamError> {
        let (short, bytes) = self.read_u_or_bytes(b)?;
        if let Some(v) = short {
            return Ok(v);
        }
        if bytes.len() > 8 {
            return Err(err("Recs u integer out of range"));
        }
        let val = bytes.iter().fold(0u64, |acc, &x| (acc << 8) | (x as u64));
        if val > i64::MAX as u64 {
            return Err(err("Recs u integer > SWord::MAX"));
        }
        Ok(val)
    }

    fn decode_nested_u(&mut self) -> Result<u64, BeamError> {
        let b = self.next_byte()?;
        if (b & 0b111) != 0 {
            return Err(err("expected nested TAG_u"));
        }
        // The `n == 7` extended-length form (`b & 0xF8 == 0xF8`) reads its
        // own length through this same nested reader, recursing once per
        // byte of crafted input. `decode_u` rejects any magnitude wider
        // than 8 bytes, so the form can never yield a value; reject the
        // byte shape here to bound the descent.

        if (b & 0xF8) == 0xF8 {
            return Err(err("recursive nested length in Recs"));
        }
        self.decode_u(b)
    }

    fn read_atom(&mut self) -> Result<Option<&'a Atom>, BeamError> {
        let b = self.next_byte()?;
        if (b & 0b111) != 2 {
            return Err(err("expected TAG_a in Recs"));
        }
        let idx = self.decode_u(b)?;
        if idx == 0 {
            return Ok(None);
        }
        let index = usize::try_from(idx - 1).map_err(|_| err("Recs atom index out of range"))?;
        let atom = self
            .atoms
            .get(index)
            .ok_or_else(|| err("Recs atom index out of range"))?;
        Ok(Some(atom))
    }

    fn decode_default_val(&mut self) -> Result<Option<NativeRecordDefault>, BeamError> {
        let b = self.next_byte()?;
        match b & 0b111 {
            0 => {
                if self.decode_u(b)? != 0 {
                    return Err(err("non-zero TAG_u default in Recs"));
                }
                Ok(None)
            }
            2 => {
                let idx = self.decode_u(b)?;
                if idx == 0 {
                    return Ok(Some(NativeRecordDefault::Inline(Term::Nil)));
                }
                let index =
                    usize::try_from(idx - 1).map_err(|_| err("Recs default atom out of range"))?;
                let atom = self
                    .atoms
                    .get(index)
                    .cloned()
                    .ok_or_else(|| err("Recs default atom out of range"))?;
                Ok(Some(NativeRecordDefault::Inline(Term::Atom(atom))))
            }
            1 => {
                let (short, bytes) = self.read_u_or_bytes(b)?;
                if let Some(v) = short {
                    return Ok(Some(NativeRecordDefault::Inline(i64_to_etf(v as i64))));
                }
                let neg = (bytes[0] & 0x80) != 0;
                let mag_be = if neg {
                    twos_comp_be(bytes)
                } else {
                    bytes.to_vec()
                };
                let mut le: Vec<u8> = mag_be.iter().rev().copied().collect();
                while le.last() == Some(&0) {
                    let _ = le.pop();
                }
                if le.len() <= 8 {
                    let mag = le
                        .iter()
                        .enumerate()
                        .fold(0u64, |acc, (i, &byte)| acc | (u64::from(byte) << (i * 8)));
                    if neg && mag <= i64::MIN.unsigned_abs() {
                        return Ok(Some(NativeRecordDefault::Inline(i64_to_etf(
                            (mag as i64).wrapping_neg(),
                        ))));
                    }
                    if !neg && mag <= i64::MAX as u64 {
                        return Ok(Some(NativeRecordDefault::Inline(i64_to_etf(mag as i64))));
                    }
                }
                Ok(Some(NativeRecordDefault::Inline(Term::BigInt(BigInt {
                    sign: if neg { Sign::Negative } else { Sign::Positive },
                    digits: le,
                }))))
            }
            7 => {
                if (b & 0x08) != 0 || (b >> 4) != 4 {
                    return Err(err("unexpected extended tag in Recs"));
                }
                let idx = self.decode_nested_u()?;
                let index = u32::try_from(idx).map_err(|_| err("Recs literal index overflow"))?;
                let term = self
                    .literals
                    .get(index as usize)
                    .cloned()
                    .ok_or_else(|| err("Recs literal out of range"))?;
                Ok(Some(NativeRecordDefault::Literal { index, term }))
            }
            _ => Err(err("unexpected tag in Recs default")),
        }
    }
}

fn i64_to_etf(n: i64) -> Term {
    if let Ok(small) = u8::try_from(n) {
        Term::SmallInteger(small)
    } else if let Ok(v) = i32::try_from(n) {
        Term::Integer(v)
    } else {
        let mut mag = n.unsigned_abs();
        let mut digits = Vec::new();
        while mag > 0 {
            digits.push((mag & 0xFF) as u8);
            mag >>= 8;
        }
        Term::BigInt(BigInt {
            sign: if n < 0 {
                Sign::Negative
            } else {
                Sign::Positive
            },
            digits,
        })
    }
}

fn twos_comp_be(bytes: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; bytes.len()];
    let mut carry = 1u16;
    for (dst, &src) in out.iter_mut().rev().zip(bytes.iter().rev()) {
        let sum = (!src as u16) + carry;
        *dst = sum as u8;
        carry = sum >> 8;
    }
    out
}
