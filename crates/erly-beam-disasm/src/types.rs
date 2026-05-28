//! Decoder for the BEAM `Type` chunk's external type table.
//!
//! OTP's `beam_disasm` resolves `z=5` typed registers through this table
//! before emitting `{tr, Reg, Type}`. The external table is deliberately
//! smaller than OTP's internal `beam_types` lattice: a primary-type bitset
//! plus optional numeric bounds and bitstring unit metadata. This module
//! mirrors that external format without importing the full compiler lattice.

use crate::error::DisasmError;

const VERSION_29: u32 = 4;
const VERSION_27: u32 = 3;
const VERSION_26: u32 = 2;

const BIT_ATOM: u16 = 1 << 0;
const BIT_BITSTRING: u16 = 1 << 1;
const BIT_CONS: u16 = 1 << 2;
const BIT_FLOAT: u16 = 1 << 3;
const BIT_FUN: u16 = 1 << 4;
const BIT_INTEGER: u16 = 1 << 5;
const BIT_MAP: u16 = 1 << 6;
const BIT_NIL: u16 = 1 << 7;
const BIT_PID: u16 = 1 << 8;
const BIT_PORT: u16 = 1 << 9;
const BIT_REFERENCE: u16 = 1 << 10;
const BIT_TUPLE: u16 = 1 << 11;
const BIT_NATIVE_RECORD: u16 = 1 << 12;

const BIT_LOWER_BOUND: u16 = 1 << 13;
const BIT_UPPER_BOUND: u16 = 1 << 14;
const BIT_UNIT: u16 = 1 << 15;

/// One primary type bit in the BEAM `Type` chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BeamTypeKind {
    /// Atom.
    Atom,
    /// Bitstring or binary-match context.
    Bitstring,
    /// Non-empty list cell.
    Cons,
    /// Floating-point number.
    Float,
    /// Function.
    Fun,
    /// Integer.
    Integer,
    /// Map.
    Map,
    /// Empty list.
    Nil,
    /// Process identifier.
    Pid,
    /// Port identifier.
    Port,
    /// Reference.
    Reference,
    /// Tuple.
    Tuple,
    /// OTP 29 native record.
    NativeRecord,
}

/// Bound used by numeric metadata in the BEAM `Type` chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BeamTypeBound {
    /// Negative infinity.
    NegInf,
    /// Finite signed 64-bit bound.
    Value(i64),
    /// Positive infinity.
    PosInf,
}

/// Numeric range metadata attached to integer / float type bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BeamTypeRange {
    /// Lower bound.
    pub low: BeamTypeBound,
    /// Upper bound.
    pub high: BeamTypeBound,
}

/// A decoded entry from the BEAM `Type` chunk.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BeamType {
    /// Primary type categories present in this entry, in OTP bit order.
    pub kinds: Vec<BeamTypeKind>,
    /// Numeric range metadata, when either bound is finite.
    pub numeric_range: Option<BeamTypeRange>,
    /// Bitstring unit in bits. Present whenever `Bitstring` is in
    /// [`Self::kinds`]. Mirrors `beam_types:decode_ext/1`: a single
    /// bitstring entry is rendered as `#t_bs_matchable{tail_unit = 1}`,
    /// while a union entry preserves unit metadata on its bitstring part.
    pub bitstring_unit: Option<u16>,
}

impl BeamType {
    fn from_bits(bits: u16, numeric_range: Option<BeamTypeRange>, raw_unit: Option<u8>) -> Self {
        let mut kinds = Vec::new();
        for (mask, kind) in [
            (BIT_ATOM, BeamTypeKind::Atom),
            (BIT_BITSTRING, BeamTypeKind::Bitstring),
            (BIT_CONS, BeamTypeKind::Cons),
            (BIT_FLOAT, BeamTypeKind::Float),
            (BIT_FUN, BeamTypeKind::Fun),
            (BIT_INTEGER, BeamTypeKind::Integer),
            (BIT_MAP, BeamTypeKind::Map),
            (BIT_NIL, BeamTypeKind::Nil),
            (BIT_PID, BeamTypeKind::Pid),
            (BIT_PORT, BeamTypeKind::Port),
            (BIT_REFERENCE, BeamTypeKind::Reference),
            (BIT_TUPLE, BeamTypeKind::Tuple),
            (BIT_NATIVE_RECORD, BeamTypeKind::NativeRecord),
        ] {
            if bits & mask != 0 {
                kinds.push(kind);
            }
        }
        let bitstring_unit = kinds.contains(&BeamTypeKind::Bitstring).then(|| {
            if kinds.len() > 1 {
                raw_unit.map(u16::from).unwrap_or(1)
            } else {
                1
            }
        });
        BeamType {
            kinds,
            numeric_range,
            bitstring_unit,
        }
    }
}

/// Decode the optional BEAM `Type` chunk into table entries.
pub(crate) fn decode_type_table(raw: Option<&[u8]>) -> Result<Vec<BeamType>, DisasmError> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    if raw.len() < 8 {
        return Err(DisasmError::MalformedTypeChunk {
            what: "header shorter than 8 bytes",
        });
    }
    let version = u32::from_be_bytes(raw[0..4].try_into().expect("slice is 4 bytes"));
    let count = u32::from_be_bytes(raw[4..8].try_into().expect("slice is 4 bytes"));
    if !matches!(version, VERSION_26 | VERSION_27 | VERSION_29) {
        return Err(DisasmError::UnsupportedTypeChunkVersion { version });
    }
    if count as usize > raw[8..].len() / 2 {
        return Err(DisasmError::MalformedTypeChunk {
            what: "declared type count exceeds remaining chunk bytes",
        });
    }

    let mut cursor = TypeCursor {
        bytes: &raw[8..],
        pos: 0,
        version,
    };
    let mut out = Vec::with_capacity(count as usize);
    for _ in 0..count {
        out.push(cursor.decode_entry()?);
    }
    if !cursor.is_empty() {
        return Err(DisasmError::MalformedTypeChunk {
            what: "trailing bytes after declared type table entries",
        });
    }
    Ok(out)
}

struct TypeCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
    version: u32,
}

impl TypeCursor<'_> {
    fn is_empty(&self) -> bool {
        self.pos == self.bytes.len()
    }

    fn decode_entry(&mut self) -> Result<BeamType, DisasmError> {
        let raw_bits = self.read_u16()?;
        if raw_bits == 0 {
            return Err(DisasmError::MalformedTypeChunk {
                what: "type entry has no primary type bits",
            });
        }
        let bits = normalise_bits(self.version, raw_bits);
        let low = if bits & BIT_LOWER_BOUND != 0 {
            BeamTypeBound::Value(self.read_i64()?)
        } else {
            BeamTypeBound::NegInf
        };
        let high = if bits & BIT_UPPER_BOUND != 0 {
            BeamTypeBound::Value(self.read_i64()?)
        } else {
            BeamTypeBound::PosInf
        };
        let raw_unit = if bits & BIT_UNIT != 0 {
            Some(self.read_u8()?)
        } else {
            None
        };
        let numeric_range = if matches!((low, high), (BeamTypeBound::NegInf, BeamTypeBound::PosInf))
        {
            None
        } else {
            Some(BeamTypeRange { low, high })
        };
        Ok(BeamType::from_bits(bits, numeric_range, raw_unit))
    }

    fn read_u8(&mut self) -> Result<u8, DisasmError> {
        let Some(byte) = self.bytes.get(self.pos).copied() else {
            return Err(DisasmError::MalformedTypeChunk {
                what: "truncated type metadata",
            });
        };
        self.pos += 1;
        Ok(byte)
    }

    fn read_u16(&mut self) -> Result<u16, DisasmError> {
        if self.bytes.len().saturating_sub(self.pos) < 2 {
            return Err(DisasmError::MalformedTypeChunk {
                what: "truncated type bits",
            });
        }
        let value = u16::from_be_bytes(
            self.bytes[self.pos..self.pos + 2]
                .try_into()
                .expect("slice is 2 bytes"),
        );
        self.pos += 2;
        Ok(value)
    }

    fn read_i64(&mut self) -> Result<i64, DisasmError> {
        if self.bytes.len().saturating_sub(self.pos) < 8 {
            return Err(DisasmError::MalformedTypeChunk {
                what: "truncated numeric bound",
            });
        }
        let value = i64::from_be_bytes(
            self.bytes[self.pos..self.pos + 8]
                .try_into()
                .expect("slice is 8 bytes"),
        );
        self.pos += 8;
        Ok(value)
    }
}

fn normalise_bits(version: u32, bits: u16) -> u16 {
    match version {
        VERSION_29 => bits,
        VERSION_27 => normalise_v27_bits(bits),
        VERSION_26 => normalise_v27_bits((bits & 0x0003) | ((bits & !0x0003) >> 1)),
        _ => unreachable!("caller validates Type chunk version"),
    }
}

fn normalise_v27_bits(bits: u16) -> u16 {
    (bits & 0x0fff) | ((bits << 1) & 0xe000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(version: u32, entries: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&version.to_be_bytes());
        bytes.extend_from_slice(&((entries.len() / 2) as u32).to_be_bytes());
        bytes.extend_from_slice(entries);
        bytes
    }

    #[test]
    fn decode_otp29_native_record() {
        let bytes = chunk(VERSION_29, &BIT_NATIVE_RECORD.to_be_bytes());
        let table = decode_type_table(Some(&bytes)).expect("Type chunk decodes");
        assert_eq!(
            table[0],
            BeamType {
                kinds: vec![BeamTypeKind::NativeRecord],
                numeric_range: None,
                bitstring_unit: None,
            }
        );
    }

    #[test]
    fn decode_otp27_any_converts_to_otp29_bit_layout() {
        let bytes = chunk(VERSION_27, &0x0fffu16.to_be_bytes());
        let table = decode_type_table(Some(&bytes)).expect("Type chunk decodes");
        assert_eq!(table[0].kinds.len(), 12);
        assert!(!table[0].kinds.contains(&BeamTypeKind::NativeRecord));
    }

    #[test]
    fn decode_integer_range() {
        let bits = BIT_INTEGER | BIT_LOWER_BOUND;
        let mut entries = Vec::new();
        entries.extend_from_slice(&bits.to_be_bytes());
        entries.extend_from_slice(&1i64.to_be_bytes());
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&VERSION_29.to_be_bytes());
        bytes.extend_from_slice(&1u32.to_be_bytes());
        bytes.extend_from_slice(&entries);

        let table = decode_type_table(Some(&bytes)).expect("Type chunk decodes");
        assert_eq!(
            table[0].numeric_range,
            Some(BeamTypeRange {
                low: BeamTypeBound::Value(1),
                high: BeamTypeBound::PosInf,
            })
        );
    }

    #[test]
    fn decode_bitstring_unit_defaults_to_one() {
        let bytes = chunk(VERSION_29, &BIT_BITSTRING.to_be_bytes());
        let table = decode_type_table(Some(&bytes)).expect("Type chunk decodes");
        assert_eq!(table[0].bitstring_unit, Some(1));
    }

    #[test]
    fn decode_single_bitstring_unit_metadata_matches_beam_disasm() {
        let bits = BIT_BITSTRING | BIT_UNIT;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&VERSION_29.to_be_bytes());
        bytes.extend_from_slice(&1u32.to_be_bytes());
        bytes.extend_from_slice(&bits.to_be_bytes());
        bytes.push(7);

        let table = decode_type_table(Some(&bytes)).expect("Type chunk decodes");
        assert_eq!(table[0].bitstring_unit, Some(1));
    }

    #[test]
    fn decode_union_bitstring_unit_metadata_matches_beam_disasm() {
        let bits = BIT_INTEGER | BIT_BITSTRING | BIT_UNIT;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&VERSION_29.to_be_bytes());
        bytes.extend_from_slice(&1u32.to_be_bytes());
        bytes.extend_from_slice(&bits.to_be_bytes());
        bytes.push(7);

        let table = decode_type_table(Some(&bytes)).expect("Type chunk decodes");
        assert_eq!(table[0].bitstring_unit, Some(7));
    }

    #[test]
    fn impossible_count_is_typed_error_before_allocation() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&VERSION_29.to_be_bytes());
        bytes.extend_from_slice(&u32::MAX.to_be_bytes());

        assert!(matches!(
            decode_type_table(Some(&bytes)),
            Err(DisasmError::MalformedTypeChunk { .. })
        ));
    }

    #[test]
    fn unsupported_version_is_typed_error() {
        let bytes = chunk(999, &BIT_INTEGER.to_be_bytes());
        assert!(matches!(
            decode_type_table(Some(&bytes)),
            Err(DisasmError::UnsupportedTypeChunkVersion { version: 999 })
        ));
    }

    #[test]
    fn truncated_bound_is_typed_error() {
        let bits = BIT_INTEGER | BIT_LOWER_BOUND;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&VERSION_29.to_be_bytes());
        bytes.extend_from_slice(&1u32.to_be_bytes());
        bytes.extend_from_slice(&bits.to_be_bytes());
        bytes.extend_from_slice(&[0; 7]);

        assert!(matches!(
            decode_type_table(Some(&bytes)),
            Err(DisasmError::MalformedTypeChunk { .. })
        ));
    }
}
