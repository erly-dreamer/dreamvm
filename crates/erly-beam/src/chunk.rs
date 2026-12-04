//! Structural chunk decoders.
//!
//! Index-table wire format (ExpT / ImpT / LocT):
//!   <<NumEntries:32, [<<I1:32, I2:32, I3:32>> || _ <- 1..NumEntries]>>
//! A structurally malformed index table (missing count word, entry
//! count running past the payload) surfaces as IndexTableMalformed.
//! Atom indices within an entry are 1-based; index 0 and out-of-range
//! atom references resolve to AtomTableMalformed.

use crate::error::BeamError;
use erly_etf::Term;
use erly_symbols::Atom;

/// Read a big-endian `u32` at `bytes[offset..offset+4]`. Caller
/// must length-guard. Indexing into the array literal avoids the
/// `try_into().unwrap()` pattern.
#[inline]
fn be_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

/// One entry in the `ExpT` (export table) chunk.
///
/// Note: `erly_etf` has its own `Export` type representing an
/// export-fun ETF term (`fun M:F/A`). These are different concepts.
/// Users importing both crates qualify with the crate prefix:
/// `erly_beam::Export` vs `erly_etf::Export`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Export {
    /// Exported function name.
    pub name: Atom,
    /// Exported function arity.
    pub arity: u32,
    /// Bytecode label.
    pub label: u32,
}

/// One entry in the `ImpT` (import table) chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Import {
    /// Module the symbol is imported from.
    pub module: Atom,
    /// Imported function name.
    pub name: Atom,
    /// Imported function arity.
    pub arity: u32,
}

/// One entry in the `LocT` (local function table) chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Local {
    /// Local function name.
    pub name: Atom,
    /// Local function arity.
    pub arity: u32,
    /// Bytecode label.
    pub label: u32,
}

/// Which source file a [`LineEntry`] refers to.
///
/// The BEAM `Line` chunk numbers files 0-based over the conceptual
/// array `[primary-source | Fnames]` (see `beam_disasm`'s
/// `array:from_list([Source] ++ Fnames)`). Index 0 is the module's own
/// source file. The `Line` chunk carries no name for it; consumers
/// derive it from module metadata, commonly the `CInf` chunk's
/// `source` compile-info key, while OTP's loader falls back to a name
/// built from the module atom (`<module>.erl`,
/// `erts/emulator/beam/beam_file.c`). Indices 1.. name the extra files
/// in [`LineTable::files`] (e.g. `-include`d headers, `-file`
/// directives).
///
/// This is why the type is a sum rather than a bare index: an ordinary
/// single-file module's lines all reference index 0, emitted on the
/// wire as a bare leading `tag_i` (and, when the file index returns to
/// 0 after visiting another, as `tag_a(0)`). Both are well-formed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineFile {
    /// Wire index 0: the module's primary source. The `Line` chunk
    /// carries no name for it; resolve it from module metadata such as
    /// the `CInf` chunk's `source` key (`compile_info`), falling back to
    /// a module-derived name the way OTP's loader does.
    Source,
    /// Wire index 1..: the 0-based index into [`LineTable::files`]
    /// (wire index minus one).
    Named(u32),
}

/// One entry in the `Line` chunk's line-number table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineEntry {
    /// The source file this entry's line number belongs to.
    pub file: LineFile,
    /// Line number within that file. Compiler-emitted entries are
    /// 1-based source lines; the wire format (like OTP's parser, which
    /// rejects only negative values) also admits a decoded `0`.
    pub line: u32,
}

/// Decoded `Line` chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineTable {
    /// Line-table layout version. Decoded tables always carry version `0`,
    /// the version emitted by OTP's `build_line_table/2`. OTP ignores an
    /// unknown version and loads the module without line information, and
    /// [`crate::ParsedBeam::lines`] does the same.
    pub version: u32,
    /// Layout-specific flag bits.
    pub flags: u32,
    /// The instruction count declared in the chunk header, stored as
    /// declared. It does not bound or size [`Self::entries`], which the
    /// line-item stream alone determines.
    pub num_instr: u32,
    /// Extra source file names ([`LineFile::Named`] entries; the module's
    /// own source is [`LineFile::Source`] and not listed here).
    pub files: Vec<String>,
    /// One entry per decoded line item (the chunk's declared line-item
    /// count). A `line` instruction in `Code` references one entry by
    /// index, and that entry names the location for the instruction run
    /// that follows it, so an entry typically covers many instructions
    /// rather than exactly one.
    pub entries: Vec<LineEntry>,
}

/// Decoded `Dbgi` chunk.
///
/// Backend selection is structural; this crate does not call into
/// the named backend module. Encrypted debug info is surfaced as
/// the [`DebugInfo::Encrypted`] variant; key handling and
/// decryption are the caller's responsibility.
#[derive(Debug, Clone)]
pub enum DebugInfo {
    /// `Backend = erl_abstract_code`. `Data = {AbstractCode,
    /// CompileOpts}`.
    Erlang {
        /// Abstract code form list.
        abstract_code: Term,
        /// Compile-option keyword list.
        compile_opts: Term,
    },
    /// `Backend = :elixir_erl`. `Data = {Version, Map, Specs}` where
    /// `Version` is typically `:elixir_v1` for current Elixir releases.
    ///
    /// The version atom is stored explicitly so callers can branch
    /// on future Elixir debug-info versions without needing a crate
    /// update. An unrecognised version atom falls through to
    /// [`DebugInfo::Other`] rather than erroring, preserving forward
    /// compatibility.
    Elixir {
        /// Debug-info format version atom (e.g. `:elixir_v1`).
        version: Atom,
        /// Module metadata map.
        metadata: Term,
        /// Type / callback list.
        specs: Term,
    },
    /// Backend we don't have a structural decoder for. Caller can
    /// introspect the raw `data` term.
    Other {
        /// Backend module name atom (e.g. `custom_backend`).
        backend: Atom,
        /// Raw payload term.
        data: Term,
    },
    /// Encrypted debug info: leading 1-byte zero marker, 1-byte
    /// mode-name length `N`, `N` raw UTF-8 bytes of the mode name,
    /// ciphertext. Decryption is out of scope for this crate.
    Encrypted {
        /// Mode-name string as found on the wire.
        mode: String,
        /// Ciphertext bytes.
        payload: Vec<u8>,
    },
    /// Empty `Dbgi` chunk: compiled with `+strip` or without
    /// `debug_info`.
    Empty,
}

// ---------------------------------------------------------------------------
// Index-table decoders (ExpT / ImpT / LocT)
// ---------------------------------------------------------------------------

/// Decode an `ExpT` or `LocT` payload into a list of `(name_idx, arity, label)`
/// triples, then resolve atoms.
///
/// Wire format: `<<Count:32, [<<I1:32, I2:32, I3:32>>]>>`.
/// A structurally malformed table surfaces as `IndexTableMalformed`;
/// an entry's atom index that is 0 or out-of-range surfaces as
/// `AtomTableMalformed`.
pub(crate) fn decode_expt(data: &[u8], atoms: &[Atom]) -> Result<Vec<Export>, BeamError> {
    let (count, entries) = read_index_table(data)?;
    let mut out = Vec::with_capacity(count);
    for (i1, i2, i3) in entries {
        let name = lookup_atom(atoms, i1)?.clone();
        out.push(Export {
            name,
            arity: i2,
            label: i3,
        });
    }
    Ok(out)
}

/// Decode an `ImpT` payload into a list of `Import` values.
pub(crate) fn decode_impt(data: &[u8], atoms: &[Atom]) -> Result<Vec<Import>, BeamError> {
    let (count, entries) = read_index_table(data)?;
    let mut out = Vec::with_capacity(count);
    for (i1, i2, i3) in entries {
        let module = lookup_atom(atoms, i1)?.clone();
        let name = lookup_atom(atoms, i2)?.clone();
        out.push(Import {
            module,
            name,
            arity: i3,
        });
    }
    Ok(out)
}

/// Decode a `LocT` payload into a list of `Local` values.
pub(crate) fn decode_loct(data: &[u8], atoms: &[Atom]) -> Result<Vec<Local>, BeamError> {
    let (count, entries) = read_index_table(data)?;
    let mut out = Vec::with_capacity(count);
    for (i1, i2, i3) in entries {
        let name = lookup_atom(atoms, i1)?.clone();
        out.push(Local {
            name,
            arity: i2,
            label: i3,
        });
    }
    Ok(out)
}

/// Parse the common `<<Count:32, [<<I1:32, I2:32, I3:32>>...]>>` layout.
///
/// Returns the count and a zero-allocation iterator over validated
/// entry bytes. A missing count word, arithmetic overflow, or an entry
/// count that runs past the payload surfaces as `IndexTableMalformed`.
fn read_index_table(
    data: &[u8],
) -> Result<(usize, impl Iterator<Item = (u32, u32, u32)> + use<'_>), BeamError> {
    if data.len() < 4 {
        return Err(BeamError::IndexTableMalformed);
    }
    let count = be_u32(data, 0) as usize;
    let entries_len = count
        .checked_mul(12)
        .ok_or(BeamError::IndexTableMalformed)?;
    let end = 4usize
        .checked_add(entries_len)
        .ok_or(BeamError::IndexTableMalformed)?;
    if end > data.len() {
        return Err(BeamError::IndexTableMalformed);
    }
    let entries = data[4..end]
        .as_chunks::<12>()
        .0
        .iter()
        .map(|entry| (be_u32(entry, 0), be_u32(entry, 4), be_u32(entry, 8)));
    Ok((count, entries))
}

/// Validate ERTS's wire index-table constraints without resolving atom zero.
pub(crate) fn validate_executable_index_table(
    data: &[u8],
    atoms: usize,
    imports: bool,
) -> Result<(), BeamError> {
    let (_, entries) = read_index_table(data)?;
    for (first, second, third) in entries {
        let atom_ok = |index: u32| index as usize <= atoms;
        let valid = if imports {
            atom_ok(first) && atom_ok(second) && third <= 255
        } else {
            atom_ok(first) && second <= 255 && third <= i32::MAX as u32
        };
        if !valid {
            return Err(BeamError::IndexTableMalformed);
        }
    }
    Ok(())
}

/// Resolve a 1-based atom index against the pre-decoded atom table.
///
/// Returns a reference rather than a clone; call sites that store the
/// atom (`Export`, `Import`, `Local` construction) clone exactly once
/// from the returned reference.
///
/// Index 0 and indices beyond the table length both surface as
/// `AtomTableMalformed`.
fn lookup_atom(atoms: &[Atom], idx: u32) -> Result<&Atom, BeamError> {
    if idx == 0 || idx as usize > atoms.len() {
        return Err(BeamError::AtomTableMalformed);
    }
    Ok(&atoms[idx as usize - 1])
}

// ---------------------------------------------------------------------------
// Line chunk decoder
// ---------------------------------------------------------------------------

/// BEAM tagged-value tag constants (bits 2-0 of the first byte).
const TAG_U: u8 = 0;
const TAG_I: u8 = 1;
const TAG_A: u8 = 2;

/// Decode a BEAM tagged value from `data` starting at byte offset `pos`.
///
/// Returns `(tag, value, payload_width, next_pos)` on success, or `None`
/// on truncation and on huge-form values that cannot fit `u64`.
/// `payload_width` is the declared byte width of the N-byte magnitude
/// form (2..=8); the shorter forms always carry non-negative values and
/// report width `0`. OTP sign-extends an N-byte `tag_i` payload to the
/// declared width (`beam_file.c` `beamreader_read_tagged`), so a value
/// at or above `2^(8 * payload_width - 1)` is a negative integer;
/// callers read line values with that domain check while file indices
/// stay unsigned.
///
/// Encoding forms (from `encode/2` in `beam_asm.erl`):
///
/// ```text
/// N < 16:        1 byte  = (N << 4) | tag.             (bit 3 = 0)
/// N in [16, 0x800):
///                2 bytes: first = ((N >> 3) & 0xE0) | tag | 0x08.  (bit3=1, bit4=0)
///                         second = N & 0xFF.
/// N >= 0x800:    N-byte form (Num in [2, 8]):
///                first = ((Num-2) << 5) | tag | 0x18.  (bit3=1, bit4=1)
///                then Num bytes of big-endian two's-complement value.
/// Huge (Num > 8): first = 0xF8 | tag.  Reject.
/// ```
fn decode_beam_tag_value(data: &[u8], pos: usize) -> Option<(u8, u64, usize, usize)> {
    let b = *data.get(pos)?;
    let tag = b & 0x07;

    if b & 0x08 == 0 {
        // 1-byte form: N in bits 7-4.
        let value = (b >> 4) as u64;
        Some((tag, value, 0, pos + 1))
    } else if b & 0x10 == 0 {
        // 2-byte form: top 3 bits of N are in bits 7-5 of first byte.
        // N = ((b >> 5) << 8) | next_byte.
        let next = *data.get(pos + 1)? as u64;
        let value = (((b >> 5) as u64) << 8) | next;
        Some((tag, value, 0, pos + 2))
    } else if b & 0xF8 == 0xF8 {
        // Huge form: 0xF8 | tag. Values this large don't appear in line
        // tables; reject so callers get a clean error.
        None
    } else {
        // N-byte form: bits 7-5 = (Num - 2), so Num = ((b >> 5) & 0x07) + 2.
        let num = ((b >> 5) & 0x07) as usize + 2;
        if num > 8 {
            // Theoretically unreachable (caught by the 0xF8 check above),
            // but be defensive.
            return None;
        }
        let end = pos + 1 + num;
        if end > data.len() {
            return None;
        }
        // Read `num` big-endian bytes into u64.
        let mut value: u64 = 0;
        for &byte in &data[pos + 1..end] {
            value = value.checked_shl(8)?.checked_add(byte as u64)?;
        }
        Some((tag, value, num, end))
    }
}

/// Decode a `Line` chunk payload into a [`LineTable`].
///
/// Wire format:
/// ```text
/// <<Ver:32, Bits:32, NumLineInstrs:32, NumLines:32, NumFnames:32,
///   Lines/binary, Fnames/binary>>
/// ```
///
/// `Lines` is a stream of BEAM tagged values emitted by
/// `encode_line_items/2`; `Fnames` is `NumFnames` entries each
/// `<<Len:16, Name:Len/binary>>`. See
/// `lib/compiler/src/beam_asm.erl::build_line_table/2` for the full
/// specification.
///
/// ## Fname index convention
///
/// Map a wire `tag_a` / running file index to a [`LineFile`].
///
/// Wire file indices are 0-based over `[primary-source | Fnames]`
/// (OTP's `array:from_list([Source] ++ Fnames)`): 0 is the module's own
/// source, 1.. are the entries in [`LineTable::files`]. `build_line_table`
/// strips OTP dict index 0 from the *emitted* `Fnames` binary
/// (`[_|Fnames1]`, `NumFnames0 - 1`), which is why `files` excludes the
/// source -- but the wire indices still address the full source-included
/// space, so wire 0 must resolve to the source, not be rejected.
fn line_file(wire: u32) -> LineFile {
    match wire {
        0 => LineFile::Source,
        n => LineFile::Named(n - 1),
    }
}

pub(crate) fn decode_line(data: &[u8]) -> Result<Option<LineTable>, BeamError> {
    // OTP reads the version word first and accepts an unknown version without
    // inspecting the rest of the chunk (`beam_file.c::parse_line_chunk`).
    if data.len() < 4 {
        return Err(BeamError::UnexpectedTermShape {
            chunk: *b"Line",
            detail: format!(
                "Line chunk version truncated: {} bytes available, 4 required",
                data.len()
            ),
        });
    }

    let version = be_u32(data, 0);
    if version != 0 {
        return Ok(None);
    }

    // Version 0 has a 5 × u32 = 20-byte header. Its structural validation
    // remains strict even though unknown future versions are ignored.
    if data.len() < 20 {
        return Err(BeamError::UnexpectedTermShape {
            chunk: *b"Line",
            detail: format!(
                "Line chunk header truncated: {} bytes available, 20 required",
                data.len()
            ),
        });
    }

    let flags = be_u32(data, 4);
    let num_instr = be_u32(data, 8);
    let num_lines = be_u32(data, 12) as usize;
    let num_fnames = be_u32(data, 16) as usize;

    // Decode the line-item stream.
    // Pre-allocation cap: each line item is at least 1 byte.
    let cap = num_lines.min(data.len());
    let mut entries: Vec<LineEntry> = Vec::with_capacity(cap);
    let mut pos = 20usize;
    // Wire fname index, 0-based over `[primary-source | Fnames]`: 0 is the
    // module's own source, 1.. are entries in `files`. Starts at 0 to match
    // OTP's `decode_lines(N, 0, ...)`, so a stream that opens with a bare
    // `tag_i` (the common single-file-module shape) is line numbers in the
    // source. Converted to a `LineFile` via `line_file` when writing entries.
    let mut current_wire_file: u32 = 0;

    let mut items_read = 0usize;
    while items_read < num_lines {
        let (tag, value, payload_width, next_pos) =
            decode_beam_tag_value(data, pos).ok_or_else(|| BeamError::UnexpectedTermShape {
                chunk: *b"Line",
                detail: format!(
                    "Line stream truncated at offset {pos} while reading entry {items_read}"
                ),
            })?;

        match tag {
            TAG_A => {
                if value > u32::MAX as u64 {
                    return Err(BeamError::UnexpectedTermShape {
                        chunk: *b"Line",
                        detail: format!(
                            "Line stream: tag_a value {value} at offset {pos} exceeds u32::MAX"
                        ),
                    });
                }
                // Wire fname indices are 0-based over `[source | Fnames]`, so
                // the valid range is 0..=num_fnames (0 = source, num_fnames =
                // the last `files` entry). An index beyond that would produce
                // a `Named` index past the end of `files`.
                let wire_fname = value as u32;
                if wire_fname as usize > num_fnames {
                    return Err(BeamError::LineFileIndexOutOfRange {
                        wire_index: wire_fname,
                        num_fnames: num_fnames as u32,
                    });
                }
                // OTP's `parse_line_chunk` updates the file state and
                // continues: a marker consumes no line item, so two
                // consecutive markers are well-formed and the last one
                // applies to the following items.
                current_wire_file = wire_fname;
                pos = next_pos;
                continue;
            }
            TAG_I => {
                // OTP sign-extends a multi-byte tag_i payload to its
                // declared width and rejects negative line values
                // (`beam_file.c` parse_line_chunk); a two-byte payload
                // of 0xFFFF is -1 there, not 65535.
                if payload_width > 0 {
                    let sign_bit = 1u64 << (payload_width * 8 - 1);
                    if value >= sign_bit {
                        return Err(BeamError::UnexpectedTermShape {
                            chunk: *b"Line",
                            detail: format!(
                                "Line stream: {payload_width}-byte tag_i payload at offset {pos} is negative ({value})"
                            ),
                        });
                    }
                }
                if value > u32::MAX as u64 {
                    return Err(BeamError::UnexpectedTermShape {
                        chunk: *b"Line",
                        detail: format!(
                            "Line stream: tag_i value {value} at offset {pos} exceeds u32::MAX"
                        ),
                    });
                }
                // A `tag_i` with `current_wire_file == 0` is the common case:
                // line numbers in the module's own source (wire index 0).
                // OTP opens every single-file module's stream this way.
                entries.push(LineEntry {
                    file: line_file(current_wire_file),
                    line: value as u32,
                });
                pos = next_pos;
            }
            TAG_U => {
                // tag_u (0) is valid in the encoding but not expected in a
                // line-item stream; encode_line_items only emits tag_i and
                // tag_a. Reject with a descriptive error.
                return Err(BeamError::UnexpectedTermShape {
                    chunk: *b"Line",
                    detail: format!(
                        "Line stream: unexpected tag_u at offset {pos} (only tag_i and tag_a are valid in line items)"
                    ),
                });
            }
            other => {
                return Err(BeamError::UnexpectedTermShape {
                    chunk: *b"Line",
                    detail: format!("Line stream: unknown tag {other} at offset {pos}"),
                });
            }
        }
        items_read += 1;
    }

    // Decode the fname entries.
    // Pre-allocation cap: each fname is at least 3 bytes (2-byte length + 1 byte minimum).
    let fname_cap = num_fnames.min((data.len().saturating_sub(pos)) / 3);
    let mut files: Vec<String> = Vec::with_capacity(fname_cap);

    for i in 0..num_fnames {
        if pos + 2 > data.len() {
            return Err(BeamError::UnexpectedTermShape {
                chunk: *b"Line",
                detail: format!(
                    "Line fnames: length-prefix for fname {i} truncated at offset {pos}"
                ),
            });
        }
        // OTP reads the name length as a *signed* 16-bit word and rejects
        // negative values (`beamreader_read_i16` + `name_length >= 0`,
        // `beam_file.c`); mirror that domain rather than admitting the
        // high half as huge positive lengths.
        let name_len_raw = i16::from_be_bytes([data[pos], data[pos + 1]]);
        if name_len_raw < 0 {
            return Err(BeamError::UnexpectedTermShape {
                chunk: *b"Line",
                detail: format!(
                    "Line fnames: negative name length {name_len_raw} for fname {i} at offset {pos}"
                ),
            });
        }
        let name_len = name_len_raw as usize;
        pos += 2;

        let name_end = pos
            .checked_add(name_len)
            .ok_or_else(|| BeamError::UnexpectedTermShape {
                chunk: *b"Line",
                detail: format!(
                    "Line fnames: name_len {name_len} for fname {i} overflows offset arithmetic"
                ),
            })?;
        if name_end > data.len() {
            return Err(BeamError::UnexpectedTermShape {
                chunk: *b"Line",
                detail: format!(
                    "Line fnames: fname {i} claims {name_len} bytes but only {} remain",
                    data.len() - pos
                ),
            });
        }

        let name = std::str::from_utf8(&data[pos..name_end])
            .map_err(|_| BeamError::UnexpectedTermShape {
                chunk: *b"Line",
                detail: format!("Line fnames: fname {i} is not valid UTF-8"),
            })?
            .to_string();

        files.push(name);
        pos = name_end;
    }

    Ok(Some(LineTable {
        version,
        flags,
        num_instr,
        files,
        entries,
    }))
}

// ---------------------------------------------------------------------------
// LitT chunk decoder
// ---------------------------------------------------------------------------

/// Decode a `LitT` chunk payload into a `Vec<Term>`.
///
/// Wire format:
/// ```text
/// <<MarkerOrSize:32, Body/binary>>
/// ```
///
/// - `MarkerOrSize == 0` (OTP 28+): `Body` is the literal table directly
///   (uncompressed form).
/// - `MarkerOrSize != 0` (OTP 27 and earlier): `Body` is a zlib-compressed
///   blob; `MarkerOrSize` is the *original* byte size used for a sanity
///   check after decompression.
///
/// The literal table itself is:
/// ```text
/// <<NumLits:32, [<<EntrySize:32, EtfBlob:EntrySize/binary>>]>>
/// ```
/// Each `EtfBlob` is a complete `term_to_binary/1` payload (with leading
/// version byte 131). Decodes via `erly_etf::decode_with_prefix`.
pub(crate) fn decode_litt(data: &[u8]) -> Result<Vec<Term>, BeamError> {
    if data.len() < 4 {
        return Err(BeamError::UnexpectedTermShape {
            chunk: *b"LitT",
            detail: format!(
                "LitT chunk too short for marker word: {} bytes available, 4 required",
                data.len()
            ),
        });
    }

    let marker_or_size = be_u32(data, 0);

    if marker_or_size == 0 {
        // OTP 28+ uncompressed: literal table starts at offset 4.
        decode_literal_table(&data[4..])
    } else {
        // OTP 27 and earlier: zlib-compressed body. Two layers of
        // defense against a zlib-bomb DoS:
        //   1. Reject markers above MAX_LITERAL_TABLE_SIZE up front --
        //      prevents the worst-case Vec::with_capacity allocation.
        //   2. Cap the decoder at marker_or_size + 1 via Read::take so
        //      a payload that inflates beyond the declared size hits
        //      the sanity-check mismatch with a clean error rather
        //      than silently growing.
        // 64 MiB is generous: real OTP modules with extreme literal
        // tables are still single-digit MiB.
        const MAX_LITERAL_TABLE_SIZE: u32 = 64 * 1024 * 1024;
        if marker_or_size > MAX_LITERAL_TABLE_SIZE {
            return Err(BeamError::UnexpectedTermShape {
                chunk: *b"LitT",
                detail: format!(
                    "LitT marker_or_size {marker_or_size} exceeds {MAX_LITERAL_TABLE_SIZE}-byte cap"
                ),
            });
        }

        #[cfg(feature = "deflate")]
        {
            use std::io::Read as _;
            let compressed = &data[4..];
            let expected_size = marker_or_size as usize;
            let take_cap = (marker_or_size as u64).saturating_add(1);
            let mut decoder = flate2::read::ZlibDecoder::new(compressed).take(take_cap);
            let mut decompressed: Vec<u8> = Vec::with_capacity(expected_size);
            decoder
                .read_to_end(&mut decompressed)
                .map_err(|e| BeamError::Decompress {
                    chunk: *b"LitT",
                    source: std::sync::Arc::new(e),
                })?;

            if decompressed.len() != expected_size {
                return Err(BeamError::UnexpectedTermShape {
                    chunk: *b"LitT",
                    detail: format!(
                        "LitT decompressed size mismatch: marker claimed {expected_size} bytes, \
                         got {} bytes",
                        decompressed.len()
                    ),
                });
            }

            decode_literal_table(&decompressed)
        }
        #[cfg(not(feature = "deflate"))]
        {
            let _ = data;
            Err(BeamError::Decompress {
                chunk: *b"LitT",
                source: std::sync::Arc::new(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    "compressed LitT requires the `deflate` feature",
                )),
            })
        }
    }
}

/// Decode the literal table body (after any decompression).
///
/// Layout: `<<NumLits:32, [<<EntrySize:32, EtfBlob:EntrySize/binary>>]>>`.
fn decode_literal_table(table: &[u8]) -> Result<Vec<Term>, BeamError> {
    if table.len() < 4 {
        return Err(BeamError::UnexpectedTermShape {
            chunk: *b"LitT",
            detail: "literal table missing num_lits header".to_string(),
        });
    }

    let num_lits = be_u32(table, 0) as usize;
    // Pre-allocation cap: each literal is at least 5 bytes (4-byte length + 1-byte ETF version).
    let cap = num_lits.min((table.len().saturating_sub(4)) / 5);
    let mut literals: Vec<Term> = Vec::with_capacity(cap);

    let mut pos = 4usize;
    for i in 0..num_lits {
        // Read the 4-byte entry size.
        if pos + 4 > table.len() {
            return Err(BeamError::UnexpectedTermShape {
                chunk: *b"LitT",
                detail: format!(
                    "LitT literal table truncated: entry {i} size header at offset {pos} \
                     extends past table end ({} bytes total)",
                    table.len()
                ),
            });
        }
        let entry_size = be_u32(table, pos) as usize;
        pos += 4;

        // Bounds-check the ETF blob.
        let blob_end = pos.checked_add(entry_size).ok_or_else(|| {
            BeamError::UnexpectedTermShape {
                chunk: *b"LitT",
                detail: format!(
                    "LitT literal table entry {i}: entry_size {entry_size} overflows offset arithmetic"
                ),
            }
        })?;
        if blob_end > table.len() {
            return Err(BeamError::UnexpectedTermShape {
                chunk: *b"LitT",
                detail: format!(
                    "LitT literal table entry {i}: entry_size {entry_size} at offset {pos} \
                     extends past table end ({} bytes total)",
                    table.len()
                ),
            });
        }

        let term = erly_etf::decode_with_prefix(&table[pos..blob_end]).map_err(|source| {
            BeamError::EtfDecode {
                chunk: *b"LitT",
                source,
            }
        })?;
        literals.push(term);
        pos = blob_end;
    }

    Ok(literals)
}

// ---------------------------------------------------------------------------
// ETF-blob chunk decoder
// ---------------------------------------------------------------------------

/// Decode a single ETF-encoded chunk payload (Attr, CInf, Docs).
///
/// The payload is a `term_to_binary/1` blob with the leading version byte
/// 131. Decodes via `erly_etf::decode_with_prefix`; wraps failures into
/// `BeamError::EtfDecode { chunk, source }`.
pub(crate) fn decode_etf_blob(chunk_id: [u8; 4], data: &[u8]) -> Result<Term, BeamError> {
    erly_etf::decode_with_prefix(data).map_err(|source| BeamError::EtfDecode {
        chunk: chunk_id,
        source,
    })
}

// ---------------------------------------------------------------------------
// Dbgi chunk decoder
// ---------------------------------------------------------------------------

/// Decode a `Dbgi` chunk payload into a [`DebugInfo`] value.
///
/// Decision tree:
///
/// 1. Empty payload -> [`DebugInfo::Empty`] (compiled with `+strip`).
/// 2. `data[0] == 0` -> encrypted form; next byte is mode-name length.
/// 3. Otherwise -> ETF tuple `{debug_info_v1, Backend, Data}`.
///
/// Wire layout for the encrypted form (verified against
/// `lib/stdlib/src/beam_lib.erl`):
/// ```text
/// <0:8, ModeNameLen:8, ModeName:ModeNameLen/binary, Ciphertext/binary>
/// ```
pub(crate) fn decode_dbgi(data: &[u8]) -> Result<DebugInfo, BeamError> {
    // --- 1. Empty payload ---------------------------------------------------
    if data.is_empty() {
        return Ok(DebugInfo::Empty);
    }

    // --- 2. Encrypted form --------------------------------------------------
    if data[0] == 0 {
        // Need at least 2 bytes for the zero marker and the mode-name length.
        if data.len() < 2 {
            return Err(BeamError::UnexpectedTermShape {
                chunk: *b"Dbgi",
                detail: "encrypted Dbgi: payload too short for mode-name length byte".to_string(),
            });
        }
        let mode_len = data[1] as usize;
        let mode_end = 2 + mode_len;
        if mode_end > data.len() {
            return Err(BeamError::UnexpectedTermShape {
                chunk: *b"Dbgi",
                detail: format!(
                    "encrypted Dbgi: mode-name length {mode_len} exceeds remaining payload"
                ),
            });
        }
        let mode = std::str::from_utf8(&data[2..mode_end])
            .map_err(|_| BeamError::UnexpectedTermShape {
                chunk: *b"Dbgi",
                detail: "encrypted Dbgi: mode name is not valid UTF-8".to_string(),
            })?
            .to_string();
        let payload = data[mode_end..].to_vec();
        return Ok(DebugInfo::Encrypted { mode, payload });
    }

    // --- 3. ETF tuple form --------------------------------------------------
    let term = erly_etf::decode_with_prefix(data).map_err(|source| BeamError::EtfDecode {
        chunk: *b"Dbgi",
        source,
    })?;

    // Top-level must be a 3-tuple {debug_info_v1, Backend, Data}.
    let elems = match &term {
        Term::Tuple(elems) => elems,
        _ => {
            return Err(BeamError::UnexpectedTermShape {
                chunk: *b"Dbgi",
                detail: format!("expected tuple, got {term:?}"),
            });
        }
    };

    if elems.len() != 3 {
        return Err(BeamError::UnexpectedTermShape {
            chunk: *b"Dbgi",
            detail: format!("expected 3-tuple, got {}-tuple", elems.len()),
        });
    }

    // Position 0: atom `debug_info_v1`.
    match &elems[0] {
        Term::Atom(a) if a.as_str() == "debug_info_v1" => {}
        _ => {
            return Err(BeamError::UnexpectedTermShape {
                chunk: *b"Dbgi",
                detail: format!(
                    "expected atom debug_info_v1 at position 0, got {:?}",
                    elems[0]
                ),
            });
        }
    }

    // Position 1: backend atom.
    let backend_atom = match &elems[1] {
        Term::Atom(a) => a.clone(),
        _ => {
            return Err(BeamError::UnexpectedTermShape {
                chunk: *b"Dbgi",
                detail: format!("expected atom backend at position 1, got {:?}", elems[1]),
            });
        }
    };

    // Borrow `elems[2]` rather than cloning the whole subtree up front:
    // the dispatch arms only keep the leaf sub-terms, so cloning the
    // entire data term and then extracting from the clone copies the
    // tree twice. For a 100KB Dbgi blob with a deeply nested abstract
    // code tree this matters.
    let data_term = &elems[2];

    match backend_atom.as_str() {
        "erl_abstract_code" => {
            // Data should be a 2-tuple {AbstractCode, CompileOpts}.
            match data_term {
                Term::Tuple(inner) if inner.len() == 2 => Ok(DebugInfo::Erlang {
                    abstract_code: inner[0].clone(),
                    compile_opts: inner[1].clone(),
                }),
                _ => Err(BeamError::UnexpectedTermShape {
                    chunk: *b"Dbgi",
                    detail: format!(
                        "erl_abstract_code: expected 2-tuple {{AbstractCode, CompileOpts}}, got {data_term:?}"
                    ),
                }),
            }
        }
        "elixir_erl" => {
            // Data should be a 3-tuple {VersionAtom, Map, Specs}.
            // Recognised: {:elixir_v1, Map, Specs} -> DebugInfo::Elixir.
            // Unrecognised version atom -> DebugInfo::Other for forward compat.
            match data_term {
                Term::Tuple(inner) if inner.len() == 3 => {
                    match &inner[0] {
                        Term::Atom(version_atom) if version_atom.as_str() == "elixir_v1" => {
                            // `inner` is already the destructured Vec from the
                            // enclosing `Term::Tuple(inner) if inner.len() == 3`
                            // guard. Clone each child directly rather than
                            // cloning the entire parent tuple and re-matching.
                            let version_term = inner[0].clone();
                            let metadata = inner[1].clone();
                            let specs = inner[2].clone();
                            let version = match &version_term {
                                Term::Atom(a) => a.clone(),
                                _ => unreachable!(
                                    "inner.len()==3 + outer guard matched \
                                     Term::Atom(\"elixir_v1\"); inner[0] is an Atom"
                                ),
                            };
                            Ok(DebugInfo::Elixir {
                                version,
                                metadata,
                                specs,
                            })
                        }
                        Term::Atom(_) => {
                            // Unrecognised version atom -- forward-compat: treat as Other.
                            Ok(DebugInfo::Other {
                                backend: backend_atom.clone(),
                                data: data_term.clone(),
                            })
                        }
                        _ => Err(BeamError::UnexpectedTermShape {
                            chunk: *b"Dbgi",
                            detail: format!(
                                "elixir_erl: expected atom at position 0 of data tuple, got {:?}",
                                inner[0]
                            ),
                        }),
                    }
                }
                _ => Err(BeamError::UnexpectedTermShape {
                    chunk: *b"Dbgi",
                    detail: format!(
                        "elixir_erl: expected 3-tuple {{Version, Map, Specs}}, got {data_term:?}"
                    ),
                }),
            }
        }
        _other => Ok(DebugInfo::Other {
            backend: backend_atom.clone(),
            data: data_term.clone(),
        }),
    }
}

#[cfg(test)]
mod executable_index_tests {
    use super::*;

    #[test]
    fn raw_indices_allow_zero_without_fabricating_names() {
        let table = |values: [u32; 3]| {
            [1_u32]
                .into_iter()
                .chain(values)
                .flat_map(u32::to_be_bytes)
                .collect::<Vec<_>>()
        };
        validate_executable_index_table(&table([0, 0, 255]), 1, true).expect("raw sentinels");
        assert!(decode_impt(&table([0, 0, 255]), &[Atom::known("module")]).is_err());
        assert!(validate_executable_index_table(&table([0, 0, 256]), 1, true).is_err());
        assert!(validate_executable_index_table(&table([2, 0, 0]), 1, true).is_err());
        validate_executable_index_table(&table([0, 255, 0]), 1, false)
            .expect("zero label and atom");
        assert!(validate_executable_index_table(&table([0, 255, u32::MAX]), 1, false).is_err());
    }
}
