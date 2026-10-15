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

/// Number of primary-type kinds in the "any type" sentinel, by Type-chunk
/// version. OTP 29 (v4) adds the native-record bit for thirteen kinds; OTP
/// 27/28 (v3) has the twelve older kinds. erly decodes each version into its
/// own primary-type universe rather than force-normalising older chunks up to
/// the v4 bit layout, so the any-type entry has exactly this many kinds.
const ANY_KIND_COUNT_V29: usize = 13;
const ANY_KIND_COUNT_V27: usize = 12;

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

/// Executable loading ignores incompatible Type bodies and their indices.
/// Tooling and supported executable versions retain checked table lookup.
pub(crate) enum TypeTable<'a> {
    Checked(&'a [BeamType]),
    Any,
}

impl TypeTable<'_> {
    pub(crate) fn get(&self, index: u32) -> Option<BeamType> {
        match self {
            Self::Checked(entries) => entries.get(index as usize).cloned(),
            Self::Any => Some(BeamType::from_bits(
                (1 << ANY_KIND_COUNT_V29) - 1,
                None,
                None,
            )),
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
    if !first_entry_is_any_sentinel(version, &out) {
        return Err(DisasmError::MalformedTypeChunk {
            what: "first type table entry is not the any-type sentinel",
        });
    }
    Ok(out)
}

/// Validate the executable table in place, keeping only its lookup bound.
/// ERTS ignores trailing bytes after the declared entries and incompatible
/// versions. The tooling decoder above retains its exhaustion contract.
pub(crate) fn validate_executable_type_table(
    raw: Option<&[u8]>,
) -> Result<Option<u32>, DisasmError> {
    let bad = |what| DisasmError::MalformedTypeChunk { what };
    let Some(raw) = raw else {
        return Ok(None);
    };
    if raw.len() < 4 {
        return Err(bad("version shorter than 4 bytes"));
    }
    let version = u32::from_be_bytes(raw[..4].try_into().expect("version word"));
    if !matches!(version, 3 | 4) {
        return Ok(None);
    }
    if raw.len() < 8 {
        return Err(bad("header shorter than 8 bytes"));
    }
    let count = u32::from_be_bytes(raw[4..8].try_into().expect("count word"));
    if count == 0 || count > i32::MAX as u32 || count as usize > raw[8..].len() / 2 {
        return Err(bad("declared type count exceeds remaining chunk bytes"));
    }
    let mut cursor = TypeCursor {
        bytes: &raw[8..],
        pos: 0,
        version,
    };
    let first = cursor.decode_entry()?;
    if !first_entry_is_any_sentinel(version, std::slice::from_ref(&first)) {
        return Err(bad("first type table entry is not the any-type sentinel"));
    }
    for _ in 1..count {
        cursor.decode_entry()?;
    }
    Ok(Some(count))
}

/// The BEAM `Type` chunk's format version, or `None` when the module carries no
/// `Type` chunk. Reads the chunk's 4-byte version header, the same word
/// [`decode_type_table`] validates against `VERSION_26 | VERSION_27 |
/// VERSION_29`.
///
/// Surfaced (on [`crate::Disassembly`]) so a caller can mirror OTP's trust
/// posture without re-parsing the chunk: OTP structurally validates and trusts
/// v3/v4 but discards v2 (`init_fallback_type_table`, `beam_file.c`). The
/// decoder itself stays version-agnostic once the header passes its
/// `matches!` gate, so the version is not otherwise observable.
///
/// Only meaningful alongside a successful [`decode_type_table`]: it returns the
/// raw header value without re-validating it, and `disassemble` reads it only
/// after `decode_type_table` has accepted (or absented) the chunk.
pub(crate) fn type_chunk_version(raw: Option<&[u8]>) -> Option<u32> {
    let raw = raw?;
    (raw.len() >= 4).then(|| u32::from_be_bytes(raw[0..4].try_into().expect("slice is 4 bytes")))
}

/// Whether `table`'s first entry is the "any type" sentinel OTP's loader
/// requires at index 0 for the versions it structurally validates: OTP 27/28
/// (v3) and OTP 29 (v4). See `beam_file.c` `parse_type_chunk_data`:
/// `LoadAssert(entries[0].type_union == BEAM_TYPE_ANY)` alongside the
/// empty-range `LoadAssert(entries[0].min > entries[0].max)`. Older chunks are
/// discarded by OTP (`init_fallback_type_table`) and never validated, so this
/// returns `true` for them: erly must not reject what OTP accepts.
///
/// The sentinel is the full primary-kind set for the version (see
/// [`ANY_KIND_COUNT_V29`] / [`ANY_KIND_COUNT_V27`]) and carries no numeric
/// range, matching OTP's empty-range assertion and the compiler's bounds-free
/// `encode_ext(any)` (`beam_asm` seeds `beam_dict:type(any, _)` at index 0).
fn first_entry_is_any_sentinel(version: u32, table: &[BeamType]) -> bool {
    let full_kind_count = match version {
        VERSION_29 => ANY_KIND_COUNT_V29,
        VERSION_27 => ANY_KIND_COUNT_V27,
        _ => return true,
    };
    matches!(
        table.first(),
        Some(entry) if entry.kinds.len() == full_kind_count && entry.numeric_range.is_none()
    )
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

    /// Wire bits of the OTP 29 any-type sentinel: all thirteen primary bits,
    /// no metadata. What the compiler emits at index 0 and the loader
    /// requires there.
    const ANY_SENTINEL_V29_BITS: u16 = (1 << ANY_KIND_COUNT_V29) - 1;

    /// Build a v29 Type chunk whose first entry is the required any-type
    /// sentinel, followed by `extra_count` further pre-encoded entries in
    /// `extra`. Inspect the entries under test at `table[1..]`.
    fn chunk_with_any(extra_count: u32, extra: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&VERSION_29.to_be_bytes());
        bytes.extend_from_slice(&(extra_count + 1).to_be_bytes());
        bytes.extend_from_slice(&ANY_SENTINEL_V29_BITS.to_be_bytes());
        bytes.extend_from_slice(extra);
        bytes
    }

    #[test]
    fn decode_otp29_native_record() {
        let bytes = chunk_with_any(1, &BIT_NATIVE_RECORD.to_be_bytes());
        let table = decode_type_table(Some(&bytes)).expect("Type chunk decodes");
        assert_eq!(
            table[1],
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
    fn type_chunk_version_reads_the_header_word() {
        // The version surfaced is the raw 4-byte header, for each version the
        // decoder accepts. v29 -> 4, v27 -> 3, v26 -> 2.
        for version in [VERSION_29, VERSION_27, VERSION_26] {
            let bytes = chunk(version, &BIT_INTEGER.to_be_bytes());
            assert_eq!(type_chunk_version(Some(&bytes)), Some(version));
        }
    }

    #[test]
    fn type_chunk_version_is_none_without_a_chunk() {
        assert_eq!(type_chunk_version(None), None);
    }

    #[test]
    fn type_chunk_version_is_none_when_header_truncated() {
        // Fewer than the 4 header bytes: no version to read. (`decode_type_table`
        // would reject this as malformed; the version reader stays total.)
        assert_eq!(type_chunk_version(Some(&[0u8, 0, 4])), None);
    }

    #[test]
    fn decode_integer_range() {
        let bits = BIT_INTEGER | BIT_LOWER_BOUND;
        let mut extra = Vec::new();
        extra.extend_from_slice(&bits.to_be_bytes());
        extra.extend_from_slice(&1i64.to_be_bytes());
        let bytes = chunk_with_any(1, &extra);

        let table = decode_type_table(Some(&bytes)).expect("Type chunk decodes");
        assert_eq!(
            table[1].numeric_range,
            Some(BeamTypeRange {
                low: BeamTypeBound::Value(1),
                high: BeamTypeBound::PosInf,
            })
        );
    }

    #[test]
    fn decode_bitstring_unit_defaults_to_one() {
        let bytes = chunk_with_any(1, &BIT_BITSTRING.to_be_bytes());
        let table = decode_type_table(Some(&bytes)).expect("Type chunk decodes");
        assert_eq!(table[1].bitstring_unit, Some(1));
    }

    #[test]
    fn decode_single_bitstring_unit_metadata_matches_beam_disasm() {
        let bits = BIT_BITSTRING | BIT_UNIT;
        let mut extra = Vec::new();
        extra.extend_from_slice(&bits.to_be_bytes());
        extra.push(7);
        let bytes = chunk_with_any(1, &extra);

        let table = decode_type_table(Some(&bytes)).expect("Type chunk decodes");
        assert_eq!(table[1].bitstring_unit, Some(1));
    }

    #[test]
    fn decode_union_bitstring_unit_metadata_matches_beam_disasm() {
        let bits = BIT_INTEGER | BIT_BITSTRING | BIT_UNIT;
        let mut extra = Vec::new();
        extra.extend_from_slice(&bits.to_be_bytes());
        extra.push(7);
        let bytes = chunk_with_any(1, &extra);

        let table = decode_type_table(Some(&bytes)).expect("Type chunk decodes");
        assert_eq!(table[1].bitstring_unit, Some(7));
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

    #[test]
    fn any_sentinel_first_entry_is_accepted() {
        // The well-formed shape the compiler emits: the any sentinel at index
        // 0, a concrete type after it.
        let bytes = chunk_with_any(1, &BIT_INTEGER.to_be_bytes());
        let table = decode_type_table(Some(&bytes)).expect("well-formed Type chunk decodes");
        assert_eq!(table[0].kinds.len(), ANY_KIND_COUNT_V29);
        assert!(table[0].numeric_range.is_none());
        assert_eq!(table[1].kinds, vec![BeamTypeKind::Integer]);
    }

    #[test]
    fn first_entry_not_any_is_rejected() {
        // Matches OTP's load-time
        // `LoadAssert(entries[0].type_union == BEAM_TYPE_ANY)`.
        let bytes = chunk(VERSION_29, &BIT_INTEGER.to_be_bytes());
        assert!(matches!(
            decode_type_table(Some(&bytes)),
            Err(DisasmError::MalformedTypeChunk { .. })
        ));
    }

    #[test]
    fn first_entry_missing_one_kind_is_rejected() {
        // All-but-one primary bit is not the any sentinel.
        let almost_any = ANY_SENTINEL_V29_BITS & !BIT_INTEGER;
        let bytes = chunk(VERSION_29, &almost_any.to_be_bytes());
        assert!(matches!(
            decode_type_table(Some(&bytes)),
            Err(DisasmError::MalformedTypeChunk { .. })
        ));
    }

    #[test]
    fn empty_table_is_rejected_for_validated_version() {
        // OTP asserts `count >= 1`; entry 0 must exist to be the any sentinel.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&VERSION_29.to_be_bytes());
        bytes.extend_from_slice(&0u32.to_be_bytes());
        assert!(matches!(
            decode_type_table(Some(&bytes)),
            Err(DisasmError::MalformedTypeChunk { .. })
        ));
    }

    #[test]
    fn v27_first_entry_not_any_is_rejected() {
        // OTP 27/28 (v3) chunks are structurally validated by OTP too.
        let bytes = chunk(VERSION_27, &BIT_INTEGER.to_be_bytes());
        assert!(matches!(
            decode_type_table(Some(&bytes)),
            Err(DisasmError::MalformedTypeChunk { .. })
        ));
    }

    #[test]
    fn v26_first_entry_not_any_is_accepted() {
        // OTP 26 (v2) Type chunks are discarded wholesale by OTP's loader
        // (`init_fallback_type_table`), never structurally validated, so erly
        // must not reject a non-any entry 0 in them.
        let bytes = chunk(VERSION_26, &BIT_INTEGER.to_be_bytes());
        assert!(decode_type_table(Some(&bytes)).is_ok());
    }
}
