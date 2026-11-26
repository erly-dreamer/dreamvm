//! Decoder for the BEAM `Type` chunk's external type table.
//!
//! OTP's `beam_disasm` resolves `z=5` typed registers through this table
//! before emitting `{tr, Reg, Type}`. The external table is deliberately
//! smaller than OTP's internal `beam_types` lattice: a primary-type bitset
//! plus optional numeric bounds and bitstring unit metadata. This module
//! mirrors that external format without importing the full compiler lattice.
//!
//! Two consumers read the same wire format with different projections:
//! tooling disassembly mirrors `beam_types:decode_ext/2` (permissive
//! metadata, exhaustion-checked, `beam_disasm` unit shape), while
//! executable admission mirrors the loader in `beam_file.c` (strict
//! metadata roles, declared-count processing, loader unit arithmetic,
//! and the v3 native-record widening).

use super::error::DisasmError;

const VERSION_29: u32 = 4;
const VERSION_27: u32 = 3;
const VERSION_26: u32 = 2;

/// Number of primary-type kinds in the "any type" sentinel, by Type-chunk
/// version. OTP 29 (v4) adds the native-record bit for thirteen kinds; OTP
/// 27/28 (v3) has the twelve older kinds. The tooling projection decodes
/// each version into its own primary-type universe rather than
/// force-normalising older chunks up to the v4 bit layout, so the any-type
/// entry has exactly this many kinds there.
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

/// ERTS's sentinel endpoints when the corresponding bound is absent
/// (`beam_types_decode_extra` initializes `min` to `MAX_SMALL + 1` and
/// `max` to `MIN_SMALL - 1`, the 64-bit small-integer edges).
const OTP_UNSET_LOWER: i64 = 1 << 59;
const OTP_UNSET_UPPER: i64 = -(1 << 59) - 1;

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
    /// Bitstring unit in bits, present whenever `Bitstring` is in
    /// [`Self::kinds`]. The projection depends on the consumer:
    /// tooling disassembly mirrors `beam_types:decode_ext/1` (a single
    /// bitstring entry is rendered as `#t_bs_matchable{tail_unit = 1}`,
    /// while a union entry preserves the raw unit metadata on its
    /// bitstring part), and executable admission uses the loader's
    /// stored interpretation (`beam_types_decode_extra`: the encoded
    /// offset plus one, singleton included).
    pub bitstring_unit: Option<u16>,
}

fn kinds_from_bits(bits: u16) -> Vec<BeamTypeKind> {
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
    kinds
}

impl BeamType {
    /// Project a decoded row. `loader_units` selects the executable
    /// interpretation OTP's loader stores for the bitstring unit; the
    /// tooling projection keeps `beam_disasm`'s shape.
    fn from_row(row: TypeRow, loader_units: bool) -> Self {
        let kinds = kinds_from_bits(row.bits);
        let numeric_range = match (row.low, row.high) {
            (None, None) => None,
            (low, high) => Some(BeamTypeRange {
                low: low.map_or(BeamTypeBound::NegInf, BeamTypeBound::Value),
                high: high.map_or(BeamTypeBound::PosInf, BeamTypeBound::Value),
            }),
        };
        let bitstring_unit = if !kinds.contains(&BeamTypeKind::Bitstring) {
            None
        } else if loader_units {
            Some(row.raw_unit.map_or(1, |unit| u16::from(unit) + 1))
        } else {
            Some(match kinds.len() {
                1 => 1,
                _ => row.raw_unit.map_or(1, u16::from),
            })
        };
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
            Self::Any => Some(BeamType::from_row(
                TypeRow {
                    bits: (1 << ANY_KIND_COUNT_V29) - 1,
                    low: None,
                    high: None,
                    raw_unit: None,
                },
                false,
            )),
        }
    }
}

/// One decoded Type-chunk row: the normalized bits word plus whichever
/// optional payloads followed it on the wire. Validation reads rows
/// without owning a [`BeamType`]; materialization projects them.
struct TypeRow {
    bits: u16,
    low: Option<i64>,
    high: Option<i64>,
    raw_unit: Option<u8>,
}

struct TypeChunkHeader<'a> {
    version: u32,
    count: u32,
    body: &'a [u8],
}

fn parse_header(raw: &[u8]) -> Result<TypeChunkHeader<'_>, DisasmError> {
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
    Ok(TypeChunkHeader {
        version,
        count,
        body: &raw[8..],
    })
}

/// Decode the optional BEAM `Type` chunk into tooling table entries
/// (mirroring `beam_disasm`'s projection). Strict about trailing bytes
/// after the declared entries.
pub(crate) fn decode_type_table(raw: Option<&[u8]>) -> Result<Vec<BeamType>, DisasmError> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let header = parse_header(raw)?;
    let mut cursor = TypeCursor {
        bytes: header.body,
        pos: 0,
        version: header.version,
    };
    let mut table = Vec::with_capacity(header.count as usize);
    for idx in 0..header.count {
        let row = cursor.read_row(false)?;
        if idx == 0 && !row_is_any_sentinel(header.version, &row) {
            return Err(DisasmError::MalformedTypeChunk {
                what: "first type table entry is not the any-type sentinel",
            });
        }
        table.push(BeamType::from_row(row, false));
    }
    if !cursor.is_empty() {
        return Err(DisasmError::MalformedTypeChunk {
            what: "trailing bytes after declared type table entries",
        });
    }
    if table.is_empty() {
        return Err(DisasmError::MalformedTypeChunk {
            what: "first type table entry is not the any-type sentinel",
        });
    }
    Ok(table)
}

/// Decode the Type table for executable materialization of a supported
/// version (3 | 4). Unlike the tooling projection, OTP's loader ends
/// processing after the declared count (`parse_type_chunk_data`), so
/// trailing bytes are ignored, and bitstring unit metadata carries the
/// loader's stored interpretation.
pub(crate) fn decode_executable_type_table(raw: &[u8]) -> Result<Vec<BeamType>, DisasmError> {
    let header = parse_header(raw)?;
    if !matches!(header.version, VERSION_27 | VERSION_29) {
        return Err(DisasmError::UnsupportedTypeChunkVersion {
            version: header.version,
        });
    }
    if header.count == 0 || header.count > i32::MAX as u32 {
        return Err(DisasmError::MalformedTypeChunk {
            what: "declared type count exceeds remaining chunk bytes",
        });
    }
    let mut cursor = TypeCursor {
        bytes: header.body,
        pos: 0,
        version: header.version,
    };
    let mut table = Vec::with_capacity(header.count as usize);
    for idx in 0..header.count {
        let row = cursor.read_row(true)?;
        if idx == 0 && !row_is_any_sentinel(header.version, &row) {
            return Err(DisasmError::MalformedTypeChunk {
                what: "first type table entry is not the any-type sentinel",
            });
        }
        table.push(BeamType::from_row(row, true));
    }
    Ok(table)
}

/// Validate the executable table in place, keeping only its lookup bound.
/// ERTS ignores trailing bytes after the declared entries and incompatible
/// versions, and requires each row's metadata to match its primary kinds
/// (`beam_types_decode_type`). The tooling decoder above retains its
/// exhaustion contract.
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
    if !matches!(version, VERSION_27 | VERSION_29) {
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
    let first = cursor.read_row(true)?;
    if !row_is_any_sentinel(version, &first) {
        return Err(bad("first type table entry is not the any-type sentinel"));
    }
    for _ in 1..count {
        let _ = cursor.read_row(true)?;
    }
    Ok(Some(count))
}

/// The BEAM `Type` chunk's format version, or `None` when the module carries no
/// `Type` chunk. Reads the chunk's 4-byte version header, the same word
/// [`decode_type_table`] validates against `VERSION_26 | VERSION_27 |
/// VERSION_29`.
///
/// Surfaced (on [`crate::Disassembly`]) so a caller can mirror OTP's trust
/// posture without re-parsing the chunk: OTP structurally validates and
/// trusts v3/v4 but discards v2 (`init_fallback_type_table`, `beam_file.c`),
/// and the executable path selects the same v3/v4-or-fallback split. The
/// version also steers the decode itself: metadata-bit normalization and
/// the required sentinel kind count are per-version, and only the tooling
/// projection accepts v2.
///
/// Only meaningful alongside a successful [`decode_type_table`]: it returns the
/// raw header value without re-validating it, and `disassemble` reads it only
/// after `decode_type_table` has accepted (or absented) the chunk.
pub(crate) fn type_chunk_version(raw: Option<&[u8]>) -> Option<u32> {
    let raw = raw?;
    (raw.len() >= 4).then(|| u32::from_be_bytes(raw[0..4].try_into().expect("slice is 4 bytes")))
}

/// Whether `row` is the "any type" sentinel OTP's loader requires at index 0
/// for the versions it structurally validates: OTP 27/28 (v3) and OTP 29
/// (v4). See `beam_file.c` `parse_type_chunk_data`: `LoadAssert(entries[0]
/// .type_union == BEAM_TYPE_ANY)` alongside `LoadAssert(entries[0].min >
/// entries[0].max)`. Older chunks are discarded by OTP
/// (`init_fallback_type_table`) and never validated, so this returns `true`
/// for them: erly must not reject what OTP accepts.
///
/// The sentinel is the full primary-kind set for the version (see
/// [`ANY_KIND_COUNT_V29`] / [`ANY_KIND_COUNT_V27`]). The loader derives
/// `min` / `max` from whichever bounds are present and defaults them to
/// `MAX_SMALL + 1` / `MIN_SMALL - 1`, so the interval is empty both when no
/// bounds are present (the compiler's `encode_ext(any)`, which
/// `beam_asm` seeds at index 0) and when present bounds encode an empty
/// interval.
fn row_is_any_sentinel(version: u32, row: &TypeRow) -> bool {
    let kind_count = match version {
        VERSION_29 => ANY_KIND_COUNT_V29,
        VERSION_27 => ANY_KIND_COUNT_V27,
        _ => return true,
    };
    let kind_mask = (1u16 << kind_count) - 1;
    (row.bits & kind_mask) == kind_mask && otp_empty_interval(row)
}

/// OTP's loader-side empty-interval rule: `min > max` over the bounds the
/// row carries, with the loader's unset endpoints standing in for absent
/// bounds.
fn otp_empty_interval(row: &TypeRow) -> bool {
    let lower = row.low.unwrap_or(OTP_UNSET_LOWER);
    let upper = row.high.unwrap_or(OTP_UNSET_UPPER);
    lower > upper
}

/// OTP's loader requires each row's metadata to match its primary kinds
/// (`beam_types_decode_type`): numeric bounds are valid only on
/// integer/float rows, unit metadata only on bitstring rows.
fn validate_row_kinds(row: &TypeRow) -> Result<(), DisasmError> {
    if (row.low.is_some() || row.high.is_some()) && row.bits & (BIT_INTEGER | BIT_FLOAT) == 0 {
        return Err(DisasmError::MalformedTypeChunk {
            what: "bound metadata on a type entry with no numeric kind",
        });
    }
    if row.raw_unit.is_some() && row.bits & BIT_BITSTRING == 0 {
        return Err(DisasmError::MalformedTypeChunk {
            what: "unit metadata on a type entry with no bitstring kind",
        });
    }
    Ok(())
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

    /// Read one row and normalize its bits. `executable` selects the
    /// loader's version widening over the tooling projection; payload
    /// presence follows the normalized metadata bits, which normalization
    /// only ever moves.
    fn read_row(&mut self, executable: bool) -> Result<TypeRow, DisasmError> {
        let raw_bits = self.read_u16()?;
        if raw_bits == 0 {
            return Err(DisasmError::MalformedTypeChunk {
                what: "type entry has no primary type bits",
            });
        }
        let bits = if executable {
            normalise_executable_bits(self.version, raw_bits)
        } else {
            normalise_bits(self.version, raw_bits)
        };
        let low = if bits & BIT_LOWER_BOUND != 0 {
            Some(self.read_i64()?)
        } else {
            None
        };
        let high = if bits & BIT_UPPER_BOUND != 0 {
            Some(self.read_i64()?)
        } else {
            None
        };
        let raw_unit = if bits & BIT_UNIT != 0 {
            Some(self.read_u8()?)
        } else {
            None
        };
        let row = TypeRow {
            bits,
            low,
            high,
            raw_unit,
        };
        if executable {
            validate_row_kinds(&row)?;
        }
        Ok(row)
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

/// The loader's executable widening (`beam_file.c` `parse_type_chunk_data`):
/// the v3 metadata bits shift up one position as in the tooling projection,
/// and a row carrying all four upper primary kinds additionally gains the
/// native-record bit. The compiler's all-twelve `any` sentinel row is the
/// common case; the forcing applies whenever the upper kind nibble is full.
fn normalise_executable_bits(version: u32, bits: u16) -> u16 {
    let bits = normalise_bits(version, bits);
    if version == VERSION_27 && bits & 0x0f00 == 0x0f00 {
        bits | BIT_NATIVE_RECORD
    } else {
        bits
    }
}

fn normalise_v27_bits(bits: u16) -> u16 {
    (bits & 0x0fff) | ((bits << 1) & 0xe000)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a Type chunk whose declared count is `entries.len() / 2`:
    /// every entry is exactly one 2-byte bits word with no metadata
    /// payloads. Entries carrying bounds or unit metadata have wider rows,
    /// so encode those chunks by hand (see `chunk_with_any` / `row_bytes`).
    fn bits_word_chunk(version: u32, entries: &[u8]) -> Vec<u8> {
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

    /// A v29 row's wire bytes: bits word plus optional payloads.
    fn row_bytes(bits: u16, payloads: &[u8]) -> Vec<u8> {
        let mut bytes = bits.to_be_bytes().to_vec();
        bytes.extend_from_slice(payloads);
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
        let bytes = bits_word_chunk(VERSION_27, &0x0fffu16.to_be_bytes());
        let table = decode_type_table(Some(&bytes)).expect("Type chunk decodes");
        assert_eq!(table[0].kinds.len(), 12);
        assert!(!table[0].kinds.contains(&BeamTypeKind::NativeRecord));
    }

    #[test]
    fn type_chunk_version_reads_the_header_word() {
        // The version surfaced is the raw 4-byte header, for each version the
        // decoder accepts. v29 -> 4, v27 -> 3, v26 -> 2.
        for version in [VERSION_29, VERSION_27, VERSION_26] {
            let bytes = bits_word_chunk(version, &BIT_INTEGER.to_be_bytes());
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
    fn executable_materialization_uses_the_loader_unit_interpretation() {
        // The compiler encodes `unit - 1` and the loader stores `raw + 1`
        // (`beam_types_decode_extra`). Union rows: tooling keeps the raw
        // byte, executable materialization adds one. Singleton rows:
        // tooling defaults to 1, executable still stores raw + 1.
        let union_bits = BIT_INTEGER | BIT_BITSTRING | BIT_UNIT;
        let union_row = row_bytes(union_bits, &[7]);
        let bytes = chunk_with_any(1, &union_row);
        let tooling = decode_type_table(Some(&bytes)).expect("tooling decodes");
        assert_eq!(tooling[1].bitstring_unit, Some(7));
        let executable = decode_executable_type_table(&bytes).expect("executable decodes");
        assert_eq!(executable[1].bitstring_unit, Some(8));

        let single_bits = BIT_BITSTRING | BIT_UNIT;
        let single_row = row_bytes(single_bits, &[7]);
        let bytes = chunk_with_any(1, &single_row);
        let tooling = decode_type_table(Some(&bytes)).expect("tooling decodes");
        assert_eq!(tooling[1].bitstring_unit, Some(1));
        let executable = decode_executable_type_table(&bytes).expect("executable decodes");
        assert_eq!(executable[1].bitstring_unit, Some(8));
    }

    #[test]
    fn executable_materialization_ignores_trailing_bytes_like_the_loader() {
        // OTP's loader ends after the declared count; the tooling
        // projection keeps its own exhaustion contract.
        let mut extra = BIT_INTEGER.to_be_bytes().to_vec();
        extra.push(0xAA);
        extra.push(0xBB);
        let bytes = chunk_with_any(1, &extra);
        assert!(decode_executable_type_table(&bytes).is_ok());
        assert!(matches!(
            decode_type_table(Some(&bytes)),
            Err(DisasmError::MalformedTypeChunk { .. })
        ));
    }

    #[test]
    fn executable_validation_rejects_bound_metadata_on_a_non_numeric_kind() {
        // OTP's `beam_types_decode_type` requires a numeric kind under the
        // bound flags; the tooling projection stays permissive.
        let bits = BIT_ATOM | BIT_LOWER_BOUND;
        let mut extra = bits.to_be_bytes().to_vec();
        extra.extend_from_slice(&1i64.to_be_bytes());
        let bytes = chunk_with_any(1, &extra);
        assert!(matches!(
            validate_executable_type_table(Some(&bytes)),
            Err(DisasmError::MalformedTypeChunk { .. })
        ));
        assert!(matches!(
            decode_executable_type_table(&bytes),
            Err(DisasmError::MalformedTypeChunk { .. })
        ));
        assert!(decode_type_table(Some(&bytes)).is_ok());
    }

    #[test]
    fn executable_validation_rejects_unit_metadata_on_a_non_bitstring_kind() {
        let bits = BIT_INTEGER | BIT_UNIT;
        let extra = row_bytes(bits, &[1]);
        let bytes = chunk_with_any(1, &extra);
        assert!(matches!(
            validate_executable_type_table(Some(&bytes)),
            Err(DisasmError::MalformedTypeChunk { .. })
        ));
        assert!(matches!(
            decode_executable_type_table(&bytes),
            Err(DisasmError::MalformedTypeChunk { .. })
        ));
        assert!(decode_type_table(Some(&bytes)).is_ok());
    }

    #[test]
    fn sentinel_accepts_min_small_lower_bound_with_unset_upper() {
        // ERTS initializes unset `max` to `MIN_SMALL - 1 = -(1 << 59) - 1`,
        // so row 0 with `low = Some(-(1 << 59))` and unset `high` still has
        // `min > max` (empty interval) and is a valid any-type sentinel.
        let bits = ANY_SENTINEL_V29_BITS | BIT_LOWER_BOUND;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&VERSION_29.to_be_bytes());
        bytes.extend_from_slice(&1u32.to_be_bytes());
        bytes.extend_from_slice(&bits.to_be_bytes());
        bytes.extend_from_slice(&(-(1i64 << 59)).to_be_bytes());
        assert!(decode_type_table(Some(&bytes)).is_ok());
        assert!(decode_executable_type_table(&bytes).is_ok());
        assert!(validate_executable_type_table(Some(&bytes)).is_ok());
    }

    #[test]
    fn executable_validation_accepts_metadata_on_matching_kinds() {
        let bits = BIT_INTEGER | BIT_FLOAT | BIT_BITSTRING | BIT_LOWER_BOUND | BIT_UNIT;
        let mut extra = bits.to_be_bytes().to_vec();
        extra.extend_from_slice(&1i64.to_be_bytes());
        extra.push(8);
        let bytes = chunk_with_any(1, &extra);
        assert!(validate_executable_type_table(Some(&bytes)).is_ok());
    }

    #[test]
    fn sentinel_accepts_present_bounds_that_encode_an_empty_interval() {
        // OTP asserts `min > max` over the loader's defaulted endpoints, so
        // a full kind mask with present bounds is still the sentinel while
        // the interval stays empty (`beam_types_decode_extra`).
        let bits = ANY_SENTINEL_V29_BITS | BIT_LOWER_BOUND | BIT_UPPER_BOUND;
        let single_row_chunk = |payload: &[u8]| {
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&VERSION_29.to_be_bytes());
            bytes.extend_from_slice(&1u32.to_be_bytes());
            bytes.extend_from_slice(&bits.to_be_bytes());
            bytes.extend_from_slice(payload);
            bytes
        };
        let mut empty = Vec::new();
        empty.extend_from_slice(&5i64.to_be_bytes());
        empty.extend_from_slice(&3i64.to_be_bytes());
        let bytes = single_row_chunk(&empty);
        assert!(decode_type_table(Some(&bytes)).is_ok());
        assert!(decode_executable_type_table(&bytes).is_ok());
        assert!(validate_executable_type_table(Some(&bytes)).is_ok());

        // A non-empty interval (min == max) is not the sentinel.
        let mut nonempty = Vec::new();
        nonempty.extend_from_slice(&5i64.to_be_bytes());
        nonempty.extend_from_slice(&5i64.to_be_bytes());
        let bytes = single_row_chunk(&nonempty);
        assert!(matches!(
            decode_type_table(Some(&bytes)),
            Err(DisasmError::MalformedTypeChunk { .. })
        ));
        assert!(matches!(
            validate_executable_type_table(Some(&bytes)),
            Err(DisasmError::MalformedTypeChunk { .. })
        ));
    }

    #[test]
    fn executable_v3_widening_gains_the_native_record_bit() {
        // A v3 row with the full upper kind nibble widens to include the
        // native-record bit on the loader route (`parse_type_chunk_data`);
        // the tooling projection keeps the twelve-old-kind universe.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&VERSION_27.to_be_bytes());
        bytes.extend_from_slice(&2u32.to_be_bytes());
        bytes.extend_from_slice(&0x0fffu16.to_be_bytes()); // v3 any sentinel
        bytes.extend_from_slice(&0x0f00u16.to_be_bytes());
        let tooling = decode_type_table(Some(&bytes)).expect("tooling decodes");
        assert!(!tooling[1].kinds.contains(&BeamTypeKind::NativeRecord));
        let executable = decode_executable_type_table(&bytes).expect("executable decodes");
        assert!(executable[1].kinds.contains(&BeamTypeKind::NativeRecord));
    }

    #[test]
    fn executable_v3_any_sentinel_widens_to_the_full_v4_kind_set() {
        // The compiler's all-twelve v3 sentinel widens to thirteen kinds,
        // which is what the loader's sentinel assertion requires.
        let bytes = bits_word_chunk(VERSION_27, &0x0fffu16.to_be_bytes());
        let executable = decode_executable_type_table(&bytes).expect("executable decodes");
        assert_eq!(executable[0].kinds.len(), ANY_KIND_COUNT_V29);
        assert!(validate_executable_type_table(Some(&bytes)).is_ok());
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
        let bytes = bits_word_chunk(999, &BIT_INTEGER.to_be_bytes());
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
        let bytes = bits_word_chunk(VERSION_29, &BIT_INTEGER.to_be_bytes());
        assert!(matches!(
            decode_type_table(Some(&bytes)),
            Err(DisasmError::MalformedTypeChunk { .. })
        ));
    }

    #[test]
    fn first_entry_missing_one_kind_is_rejected() {
        // All-but-one primary bit is not the any sentinel.
        let almost_any = ANY_SENTINEL_V29_BITS & !BIT_INTEGER;
        let bytes = bits_word_chunk(VERSION_29, &almost_any.to_be_bytes());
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
        let bytes = bits_word_chunk(VERSION_27, &BIT_INTEGER.to_be_bytes());
        assert!(matches!(
            decode_type_table(Some(&bytes)),
            Err(DisasmError::MalformedTypeChunk { .. })
        ));
    }

    #[test]
    fn v26_first_entry_not_any_is_accepted() {
        // Tooling projection: OTP 26 (v2) Type chunks decode with their own
        // bit layout and are exempt from the index-0 any-sentinel
        // requirement (`beam_types:decode_ext`), so a non-any first entry
        // is accepted here. Executable loading instead discards a v2 body
        // wholesale and resolves typed registers through the any-type
        // fallback; that split is pinned by the real-fixture test
        // `executable_ignored_types_do_not_relax_other_table_references`.
        let bytes = bits_word_chunk(VERSION_26, &BIT_INTEGER.to_be_bytes());
        assert!(decode_type_table(Some(&bytes)).is_ok());
    }
}
