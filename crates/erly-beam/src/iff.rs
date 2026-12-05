//! IFF container parser and chunk index.
//!
//! BEAM files are an EA IFF 1985 form with type `BEAM`. Layout:
//!
//! ```text
//! +--------+--------+----------+--------+--------+--------+ ...
//! | "FOR1" |  Size  |  "BEAM"  | "Chk1" | CSize1 |  data  | pad
//! +--------+--------+----------+--------+--------+--------+ ...
//! ```
//!
//! Each chunk has a 4-byte ASCII id, a 32-bit big-endian size, that
//! many bytes of payload, and 0..=3 zero bytes of padding so the
//! next chunk starts on a 4-byte boundary. Reference:
//! `lib/compiler/src/beam_asm.erl::build_chunks/1` in the OTP source
//! tree.

use std::borrow::Cow;
#[cfg(feature = "deflate")]
use std::io::Read;

use md5::{Digest, Md5};

use crate::chunk::{
    decode_dbgi, decode_etf_blob, decode_expt, decode_impt, decode_line, decode_litt, decode_loct,
    validate_executable_index_table,
};
use crate::error::{BeamError, EncodeError};
use erly_etf::Term;
use erly_symbols::Atom;

/// 4-byte ASCII chunk identifier (e.g. `*b"AtU8"`).
pub type ChunkId = [u8; 4];

/// Which atom-table chunk a BEAM file carried.
///
/// Modern toolchains (OTP 20+) emit a UTF-8 `AtU8` chunk. Files compiled
/// by OTP 20-or-earlier carry the legacy latin-1 `Atom` chunk instead.
///
/// Both are decoded transparently, but the variant is reported so a
/// caller can apply C BEAM's policy. The C BEAM loader **rejects** a
/// file that has only the obsolete `Atom` chunk: `beamfile_read` sets
/// `BEAMFILE_READ_OBSOLETE_ATOM_TABLE` when the `AtU8` chunk is absent and
/// the `Atom` chunk is present, and `beam_load.c` turns that into the load
/// error `"please re-compile this module with an Erlang/OTP <REL> compiler
/// or update your Erlang/OTP version"` (`PLEASE_RECOMPILE`).
/// Reference: `erts/emulator/beam/beam_file.c` (`beamfile_read`,
/// `UTF8_ATOM_CHUNK` / `OBSOLETE_ATOM_CHUNK`) and
/// `erts/emulator/beam/beam_load.c` (`BEAMFILE_READ_OBSOLETE_ATOM_TABLE`),
/// verified against OTP 29.
///
/// This crate surfaces the variant as a fact and does not enforce a policy.
/// A caller matching C BEAM rejects when
/// [`atom_encoding`](ParsedBeam::atom_encoding) returns
/// [`AtomEncoding::Latin1Obsolete`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AtomEncoding {
    /// The modern UTF-8 `AtU8` chunk (OTP 20+). C BEAM accepts these.
    Utf8,
    /// The obsolete latin-1 `Atom` chunk (OTP 20-or-earlier). C BEAM
    /// **rejects** a file whose only atom table is this chunk.
    Latin1Obsolete,
}

/// Read a big-endian `u32` at `bytes[offset..offset+4]`.
///
/// Caller must have length-guarded the slice; the helper avoids
/// `try_into().unwrap()` by indexing directly into the array
/// literal, so the only panic source is the index access itself
/// (which mirrors what the surrounding bounds checks already
/// guarantee).
#[inline]
fn be_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

/// A parsed BEAM file.
///
/// Holds the chunk index plus a pre-decoded atom table. Plain IFF inputs
/// borrow directly from the caller's slice; gzip-wrapped `.beam` inputs
/// (`0x1f 0x8b`, emitted by `compile:file/2` with `compressed`) are
/// transparently decompressed into owned storage.
#[derive(Debug, Clone)]
pub struct ParsedBeam<'a> {
    container: Cow<'a, [u8]>,
    spans: Vec<ChunkSpan>,
    atoms: Vec<Atom>,
    atom_encoding: AtomEncoding,
}

#[derive(Debug, Clone, Copy)]
struct ChunkSpan {
    id: ChunkId,
    start: usize,
    end: usize,
}

/// A single raw chunk: 4-byte id and a borrowed slice of payload
/// bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawChunk<'a> {
    /// 4-byte ASCII chunk identifier.
    pub id: ChunkId,
    /// Chunk payload bytes (without the trailing 4-byte alignment
    /// pad).
    pub data: &'a [u8],
}

/// An owned BEAM chunk: the write-side companion to [`RawChunk`].
///
/// `RawChunk` borrows its payload straight out of parsed input (zero-copy
/// fast path). `Chunk` owns its bytes, so a caller can substitute a payload
/// before re-emit: parse, call [`ParsedBeam::to_chunks`], edit the bytes of
/// the chunk(s) you want to change (decode and re-encode an ETF-bearing chunk
/// through `erly-etf`, for example), then [`encode_chunks`].
///
/// Substituting the payload of `Dbgi`, `Docs`, `CInf`, or `Attr` does not
/// change a module's `module_md5`: none of those ids are in the MD5
/// significant-chunk set (`beam_lib:md5_chunks/0`), so a metadata-only
/// rewrite preserves module identity. See [`module_md5_from_chunks`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    /// 4-byte ASCII chunk identifier.
    pub id: ChunkId,
    /// Owned chunk payload bytes (without the trailing 4-byte alignment pad).
    pub data: Vec<u8>,
}

/// Private accessor shared by the borrowed ([`RawChunk`]) and owned
/// ([`Chunk`]) chunk types so the encode path has one implementation.
trait BeamChunk {
    fn id(&self) -> ChunkId;
    fn data(&self) -> &[u8];
}

impl<'a> BeamChunk for RawChunk<'a> {
    fn id(&self) -> ChunkId {
        self.id
    }
    fn data(&self) -> &[u8] {
        self.data
    }
}

impl BeamChunk for Chunk {
    fn id(&self) -> ChunkId {
        self.id
    }
    fn data(&self) -> &[u8] {
        &self.data
    }
}

/// Hard upper bound (`64 MiB`) on decompressed bytes read from a gzip-wrapped
/// `.beam` stream (`0x1f 0x8b`), bounding both the declared `FOR1` form size
/// and any trailing gzip members against decompression bombs.
pub const MAX_DECOMPRESSED_BEAM_BYTES: usize = 64 * 1024 * 1024;

/// Transparently decompress a compiler-produced gzip `.beam` stream (`0x1f 0x8b`),
/// or borrow plain `FOR1...BEAM` bytes verbatim without copying.
///
/// Enforces [`MAX_DECOMPRESSED_BEAM_BYTES`] (`64 MiB`) both up front on the
/// declared `FOR1...BEAM` form length and across the underlying gzip stream
/// (including trailing members) via `Read::take`, so a gzip bomb cannot cause
/// unbounded allocation or an unbounded trailing-drain loop.
pub fn decompress_beam(bytes: &[u8]) -> Result<Cow<'_, [u8]>, BeamError> {
    if !bytes.starts_with(b"\x1f\x8b") {
        return Ok(Cow::Borrowed(bytes));
    }
    #[cfg(not(feature = "deflate"))]
    {
        Err(BeamError::Decompress {
            chunk: *b"BEAM",
            source: std::sync::Arc::new(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "gzip BEAM decompression requires the `deflate` feature",
            )),
        })
    }
    #[cfg(feature = "deflate")]
    {
        let map_gz = |e: std::io::Error| BeamError::Decompress {
            chunk: *b"BEAM",
            source: std::sync::Arc::new(e),
        };
        let mut decoder =
            flate2::read::MultiGzDecoder::new(bytes).take((MAX_DECOMPRESSED_BEAM_BYTES as u64) + 1);
        let mut header = [0u8; 12];
        decoder.read_exact(&mut header).map_err(map_gz)?;
        if &header[..4] != b"FOR1" || &header[8..] != b"BEAM" {
            return Err(BeamError::InvalidMagic);
        }
        let declared = be_u32(&header, 4) as usize;
        let length = declared
            .checked_add(8)
            .filter(|len| *len >= header.len() && *len <= MAX_DECOMPRESSED_BEAM_BYTES)
            .ok_or(BeamError::BadFormSize {
                declared,
                actual: header.len(),
            })?;
        let mut form = Vec::new();
        form.try_reserve_exact(header.len()).map_err(|_| {
            map_gz(std::io::Error::new(
                std::io::ErrorKind::OutOfMemory,
                "gzip BEAM header capacity overflow",
            ))
        })?;
        form.extend_from_slice(&header);
        let mut scratch = [0u8; 8192];
        while form.len() < length {
            let count = scratch.len().min(length - form.len());
            decoder.read_exact(&mut scratch[..count]).map_err(map_gz)?;
            form.try_reserve_exact(count).map_err(|_| {
                map_gz(std::io::Error::new(
                    std::io::ErrorKind::OutOfMemory,
                    "gzip BEAM form capacity overflow",
                ))
            })?;
            form.extend_from_slice(&scratch[..count]);
        }
        let mut total_decompressed = form.len();
        loop {
            let n = decoder.read(&mut scratch).map_err(map_gz)?;
            if n == 0 {
                break;
            }
            total_decompressed = total_decompressed.saturating_add(n);
            if total_decompressed > MAX_DECOMPRESSED_BEAM_BYTES {
                return Err(map_gz(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "decompressed gzip BEAM stream exceeds MAX_DECOMPRESSED_BEAM_BYTES",
                )));
            }
        }
        Ok(Cow::Owned(form))
    }
}

// The tooling and executable entries share the byte-level container walk.
fn parse_chunk_spans(bytes: &[u8]) -> Result<Vec<ChunkSpan>, BeamError> {
    // --- 1. Header validation ------------------------------------------
    if bytes.len() < 12 {
        return Err(BeamError::Truncated {
            offset: 0,
            needed: 12 - bytes.len(),
        });
    }
    if &bytes[0..4] != b"FOR1" || &bytes[8..12] != b"BEAM" {
        return Err(BeamError::InvalidMagic);
    }

    // --- 2. Form size check --------------------------------------------
    let declared = be_u32(bytes, 4) as usize;
    // IFF convention: declared size covers everything after the FOR1+size
    // pair (i.e. starting from the BEAM tag), so total form occupies
    // bytes[0..8+declared].
    let total_expected = 8usize.checked_add(declared).ok_or(BeamError::BadFormSize {
        declared,
        actual: bytes.len(),
    })?;
    if total_expected > bytes.len() {
        return Err(BeamError::BadFormSize {
            declared,
            actual: bytes.len(),
        });
    }
    // Trailing bytes past form end are silently ignored.
    let form_end = total_expected;

    // --- 3. Chunk walk -------------------------------------------------
    let mut spans: Vec<ChunkSpan> = Vec::new();
    let mut pos = 12usize;

    while pos < form_end {
        let remaining = form_end - pos;
        if remaining < 8 {
            return Err(BeamError::Truncated {
                offset: pos,
                needed: 8 - remaining,
            });
        }

        // Validate 4-byte ASCII chunk id.
        let id: ChunkId = [bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]];
        for &b in &id {
            if !(b' '..=b'~').contains(&b) {
                return Err(BeamError::NonAsciiChunkId { offset: pos });
            }
        }

        let size = be_u32(bytes, pos + 4) as usize;
        let data_start = pos + 8;

        // Overflow-safe check that the chunk data fits inside the form.
        // `actual` = bytes from data_start to form_end, i.e. how many
        // bytes were actually available for the chunk payload. Matches
        // OTP `beam_lib:chunk_too_big/4`'s `Len` field.
        let data_end = chunk_data_end(id, pos, data_start, size, form_end)?;

        spans.push(ChunkSpan {
            id,
            start: data_start,
            end: data_end,
        });

        // Advance past payload plus 4-byte alignment pad. Computing
        // `pad` from `data_end`'s already-validated slot avoids
        // naked arithmetic on the user-supplied `size`.
        let pad = (4 - (size % 4)) % 4;
        pos = data_end + pad;
    }
    Ok(spans)
}

impl<'a> ParsedBeam<'a> {
    /// Parse a BEAM IFF form (plain or gzip-wrapped) from raw bytes.
    ///
    /// Returns a [`ParsedBeam`] with chunks indexed and the atom
    /// table pre-decoded. Malformed input surfaces as a typed
    /// [`BeamError`] (bad magic, truncation, oversized chunks,
    /// atom-table corruption, decompression error, missing mandatory chunks).
    pub fn parse(bytes: &'a [u8]) -> Result<Self, BeamError> {
        let container = decompress_beam(bytes)?;
        let spans = parse_chunk_spans(&container)?;

        // --- 4. Atom table decode ------------------------------------------
        let (atoms, atom_encoding) = decode_atom_table(&container, &spans)?;

        // --- 5. Mandatory-chunk gate ---------------------------------------
        for required in [b"Code", b"ExpT", b"ImpT", b"StrT"] {
            if !spans.iter().any(|c| &c.id == required) {
                return Err(BeamError::MandatoryChunkMissing { id: *required });
            }
        }

        Ok(ParsedBeam {
            container,
            spans,
            atoms,
            atom_encoding,
        })
    }

    /// Parse the chunk index used by executable admission (plain or gzip-wrapped).
    ///
    /// Selects final chunk occurrences before decoding atoms, treats empty
    /// optional tables as absent, and permits an absent string table. A modern
    /// atom table supersedes an obsolete table, including for module MD5.
    /// Without modern atoms, [`Self::atom_encoding`] retains the obsolete-table
    /// signal so the executable caller can reject it with its own error type.
    ///
    /// Unlike [`Self::parse`], this index is not a verbatim tooling image.
    /// Plain IFF inputs still borrow the original bytes; gzip-wrapped `.beam`
    /// streams (`0x1f 0x8b`) are transparently decompressed.
    ///
    /// # Errors
    ///
    /// Returns [`BeamError`] for malformed IFF framing, gzip decompression
    /// errors, signed executable FORM lengths, missing required chunks, or a
    /// malformed selected atom table.
    pub fn parse_executable(bytes: &'a [u8]) -> Result<Self, BeamError> {
        let container = decompress_beam(bytes)?;
        if container.len() >= 8 {
            let declared = be_u32(&container, 4) as usize;
            if !(4..=i32::MAX as usize).contains(&declared) {
                return Err(BeamError::BadFormSize {
                    declared,
                    actual: container.len(),
                });
            }
        }
        let mut spans = parse_chunk_spans(&container)?;
        let mut seen = std::collections::HashSet::new();
        spans.reverse();
        spans.retain(|span| seen.insert(span.id));
        spans.reverse();
        let modern = spans.iter().any(|span| &span.id == b"AtU8");
        spans.retain(|span| {
            if modern && &span.id == b"Atom" {
                return false;
            }
            span.start < span.end
                || !matches!(
                    &span.id,
                    b"Attr" | b"CInf" | b"Line" | b"LocT" | b"FunT" | b"LitT" | b"Recs" | b"Type"
                )
        });
        let (atoms, atom_encoding) = decode_atom_table(&container, &spans)?;
        for required in [b"Code", b"ExpT", b"ImpT"] {
            if !spans
                .iter()
                .any(|span| &span.id == required && span.start < span.end)
            {
                return Err(BeamError::MandatoryChunkMissing { id: *required });
            }
        }
        for (id, imports) in [(b"ImpT", true), (b"ExpT", false)] {
            let span = spans
                .iter()
                .find(|span| &span.id == id)
                .expect("required selected table");
            validate_executable_index_table(
                &container[span.start..span.end],
                atoms.len(),
                imports,
            )?;
        }
        Ok(Self {
            container,
            spans,
            atoms,
            atom_encoding,
        })
    }

    /// Construct a `ParsedBeam` directly from raw chunks, bypassing all parse
    /// validation gates. Intended only for unit tests that need to exercise
    /// `encode()` error paths (e.g. missing mandatory chunks) that `parse()`
    /// would reject before `encode()` is ever reached.
    #[cfg(test)]
    pub(crate) fn from_chunks_for_test(chunks: Vec<RawChunk<'a>>) -> Self {
        let mut buf = Vec::new();
        let mut spans = Vec::with_capacity(chunks.len());
        for chunk in chunks {
            let start = buf.len();
            buf.extend_from_slice(chunk.data);
            let end = buf.len();
            spans.push(ChunkSpan {
                id: chunk.id,
                start,
                end,
            });
        }
        ParsedBeam {
            container: Cow::Owned(buf),
            spans,
            atoms: Vec::new(),
            atom_encoding: AtomEncoding::Utf8,
        }
    }

    /// Whether the input `.beam` was gzip-compressed (`0x1f 0x8b`).
    pub fn is_gzipped(&self) -> bool {
        matches!(self.container, Cow::Owned(_))
    }

    /// Indexed chunks in their on-disk order. [`Self::parse_executable`]
    /// includes only selected entries; [`Self::parse`] includes every chunk.
    /// Order matters for the
    /// atom-table chunk, which must precede anything that
    /// references atoms by index.
    pub fn chunks(&self) -> Vec<RawChunk<'_>> {
        self.spans
            .iter()
            .map(|s| RawChunk {
                id: s.id,
                data: &self.container[s.start..s.end],
            })
            .collect()
    }

    /// Look up the first chunk matching the given 4-byte id.
    pub fn chunk(&self, id: &ChunkId) -> Option<RawChunk<'_>> {
        self.spans.iter().find(|s| &s.id == id).map(|s| RawChunk {
            id: s.id,
            data: &self.container[s.start..s.end],
        })
    }

    /// Pre-decoded atom table, indexed 1-based per OTP convention
    /// (`atoms()[i - 1]` returns the atom referenced by chunk-level
    /// index `i`).
    pub fn atoms(&self) -> &[Atom] {
        &self.atoms
    }

    /// Which atom-table chunk variant the file carried.
    ///
    /// [`AtomEncoding::Utf8`] for the modern `AtU8` chunk (OTP 20+),
    /// [`AtomEncoding::Latin1Obsolete`] for the legacy latin-1 `Atom` chunk
    /// (OTP 20-or-earlier). erly decodes both; this lets a caller apply
    /// C BEAM's policy of rejecting obsolete-`Atom`-only files. See
    /// [`AtomEncoding`] for the OTP citation. A caller matching C BEAM
    /// rejects when this returns [`AtomEncoding::Latin1Obsolete`].
    pub fn atom_encoding(&self) -> AtomEncoding {
        self.atom_encoding
    }

    // -----------------------------------------------------------------------
    // Structural chunk decoders
    // -----------------------------------------------------------------------

    /// Decoded `ExpT` (export table) chunk.
    ///
    /// The chunk's presence is guaranteed by the mandatory-chunk gate in
    /// `parse()`; the `Result` covers atom-table corruption surfaced by
    /// `decode_expt` (e.g. an entry referencing an atom index outside the
    /// `AtU8` table). An empty chunk (no exports) legitimately decodes to
    /// an empty `Vec`.
    pub fn exports(&self) -> Result<Vec<crate::chunk::Export>, BeamError> {
        match self.chunk(b"ExpT") {
            // The mandatory-chunk gate in `parse()` ensures `ExpT` is present;
            // reaching `None` here would mean the gate was bypassed.
            Some(c) => decode_expt(c.data, &self.atoms),
            None => unreachable!(
                "ExpT is a mandatory chunk per the parse-time gate -- \
                 None here is an invariant violation in the gate"
            ),
        }
    }

    /// Decoded `ImpT` (import table) chunk.
    ///
    /// The chunk's presence is guaranteed by the mandatory-chunk gate in
    /// `parse()`; the `Result` covers atom-table corruption surfaced by
    /// `decode_impt` (e.g. an entry referencing an atom index outside the
    /// `AtU8` table). An empty chunk (no imports) legitimately decodes to
    /// an empty `Vec`.
    pub fn imports(&self) -> Result<Vec<crate::chunk::Import>, BeamError> {
        match self.chunk(b"ImpT") {
            // The mandatory-chunk gate in `parse()` ensures `ImpT` is present;
            // reaching `None` here would mean the gate was bypassed.
            Some(c) => decode_impt(c.data, &self.atoms),
            None => unreachable!(
                "ImpT is a mandatory chunk per the parse-time gate -- \
                 None here is an invariant violation in the gate"
            ),
        }
    }

    /// Decoded `LocT` (local function table) chunk.
    ///
    /// `LocT` is optional in OTP; returns an empty `Vec` if the chunk
    /// is absent.
    pub fn locals(&self) -> Result<Vec<crate::chunk::Local>, BeamError> {
        match self.chunk(b"LocT") {
            Some(c) => decode_loct(c.data, &self.atoms),
            None => Ok(Vec::new()),
        }
    }

    /// Decoded `Attr` chunk as an ETF term, or `None` if absent.
    pub fn attributes(&self) -> Option<Result<Term, BeamError>> {
        self.chunk(b"Attr")
            .map(|c| decode_etf_blob(*b"Attr", c.data))
    }

    /// Decoded `CInf` chunk as an ETF term, or `None` if absent.
    pub fn compile_info(&self) -> Option<Result<Term, BeamError>> {
        self.chunk(b"CInf")
            .map(|c| decode_etf_blob(*b"CInf", c.data))
    }

    /// Decoded `Dbgi` chunk, or `None` if absent.
    ///
    /// The chunk is a `term_to_binary({debug_info_v1, Backend, Data})`
    /// blob, except when encrypted (starts with a zero byte) or empty.
    /// Without the `debug_info` option the compiler still writes the
    /// envelope, with abstract code `none`. See [`crate::DebugInfo`] for
    /// the full dispatch tree.
    pub fn dbgi(&self) -> Option<Result<crate::chunk::DebugInfo, BeamError>> {
        self.chunk(b"Dbgi").map(|c| decode_dbgi(c.data))
    }

    /// Decoded version-0 `Line` chunk, or `None` if absent or unsupported.
    ///
    /// Whether a `Line` chunk is present depends on the compiler option set,
    /// not on the `debug_info` option, which only controls whether the `Dbgi`
    /// chunk carries abstract code.
    /// The `slim` option (OTP 25+) omits `Line` as part of its size-optimised
    /// output. Modules compiled without any line-number options include a
    /// `Line` chunk; modules built with `+slim` do not.
    ///
    /// OTP's loader reads the version word first and, when it is not zero,
    /// accepts the module while discarding its line information
    /// (`beam_file.c::parse_line_chunk`). This accessor mirrors that behavior:
    /// an unknown version returns `None`. The raw chunk remains available
    /// through [`Self::chunk`]. A malformed version-0 table still returns a
    /// typed error.
    /// Reference: `build_line_table/2` and the `slim` branch in
    /// `lib/compiler/src/beam_asm.erl`.
    pub fn lines(&self) -> Option<Result<crate::chunk::LineTable, BeamError>> {
        self.chunk(b"Line").and_then(|c| match decode_line(c.data) {
            Ok(Some(table)) => Some(Ok(table)),
            Ok(None) => None,
            Err(error) => Some(Err(error)),
        })
    }

    /// Decoded `Docs` chunk as an ETF term, or `None` if absent.
    ///
    /// `Docs` follows the EEP 48 shape when present; the payload is
    /// returned as a raw [`Term`] for the caller to interpret.
    pub fn documentation(&self) -> Option<Result<Term, BeamError>> {
        self.chunk(b"Docs")
            .map(|c| decode_etf_blob(*b"Docs", c.data))
    }

    /// Decoded `LitT` (literal table) chunk, or `None` if absent.
    ///
    /// Both the zlib-compressed form (written by OTP 27 and earlier, and by
    /// the current compiler under `compressed_literals`) and the
    /// uncompressed form (the OTP 28+ default) are handled transparently.
    /// The leading `u32` word
    /// is the discriminant: `0` means uncompressed; any other value is the
    /// original-byte-size header for the compressed body.
    ///
    /// Returns `None` when the chunk is not present (modules with no
    /// literals in the source do not emit a `LitT` chunk). The inner
    /// `Result` carries decode or decompression errors when the chunk is
    /// present but malformed.
    pub fn literals(&self) -> Option<Result<Vec<Term>, BeamError>> {
        self.chunk(b"LitT").map(|c| decode_litt(c.data))
    }

    /// Decoded OTP 29 `"Recs"` (native-record metadata) chunk, or `None` if absent.
    ///
    /// Decodes `LitT` automatically when present to resolve literal default values.
    /// Call [`Self::native_records_with_literals`] when `LitT` has already been
    /// decoded by the caller.
    pub fn native_records(&self) -> Option<Result<Vec<crate::recs::NativeRecordDef>, BeamError>> {
        let raw = self.chunk(b"Recs")?;
        let literals = match self.literals() {
            Some(Ok(lits)) => lits,
            Some(Err(err)) => return Some(Err(err)),
            None => Vec::new(),
        };
        Some(crate::recs::decode_recs_chunk(
            raw.data,
            &self.atoms,
            &literals,
        ))
    }

    /// Decoded OTP 29 `"Recs"` chunk using a pre-decoded `literals` slice.
    pub fn native_records_with_literals(
        &self,
        literals: &[Term],
    ) -> Option<Result<Vec<crate::recs::NativeRecordDef>, BeamError>> {
        let raw = self.chunk(b"Recs")?;
        Some(crate::recs::decode_recs_chunk(
            raw.data,
            &self.atoms,
            literals,
        ))
    }

    /// Decoded OTP 28/29 `"DbgB"` (`+beam_debug_info`) chunk, or `None` if absent.
    ///
    /// Returns `Some(Ok(None))` when `"DbgB"` is present with an unsupported
    /// future version word or zero items (matching `beam_file.c`). The chunk
    /// header is classified first, so those outcomes never surface an
    /// unrelated `LitT` decode error.
    pub fn dbgb(&self) -> Option<Result<Option<crate::dbgb::BeamDebugInfo>, BeamError>> {
        let raw = self.chunk(b"DbgB")?;

        if raw.data.is_empty() {
            // OTP gates every optional chunk on `size > 0`: an empty
            // `"DbgB"` is absent debug information.
            return None;
        }
        if crate::dbgb::dbgb_header_decides_without_operands(raw.data) {
            return Some(Ok(None));
        }
        let literals = match self.literals() {
            Some(Ok(lits)) => lits,
            Some(Err(err)) => return Some(Err(err)),
            None => Vec::new(),
        };
        Some(
            crate::dbgb::decode_dbgb_chunk(raw.data, &self.atoms, &literals)
                .map_err(BeamError::DbgBChunk),
        )
    }

    /// Decoded OTP 28/29 `"DbgB"` chunk using a pre-decoded `literals` slice.
    pub fn dbgb_with_literals(
        &self,
        literals: &[Term],
    ) -> Option<Result<Option<crate::dbgb::BeamDebugInfo>, BeamError>> {
        let raw = self.chunk(b"DbgB")?;
        Some(
            crate::dbgb::decode_dbgb_chunk(raw.data, &self.atoms, literals)
                .map_err(BeamError::DbgBChunk),
        )
    }

    /// Re-emit a BEAM file from the parsed value.
    ///
    /// Chunks re-emit their borrowed bytes; padding bytes are written
    /// as zero, overwriting any non-zero pad in the source. Chunk order
    /// is preserved from the original.
    ///
    /// Returns [`EncodeError::FormSizeOverflow`],
    /// [`EncodeError::ChunkSizeOverflow`],
    /// [`EncodeError::MandatoryChunkMissing`], or
    /// [`EncodeError::NonAsciiChunkId`] if the total form size or any
    /// individual chunk payload exceeds the 4 GiB `u32::MAX` IFF limit,
    /// if any of the OTP-mandatory chunks (`Code`, `ExpT`, `ImpT`,
    /// `StrT`) or an atom table (`AtU8` or `Atom`) is absent, or if a
    /// chunk id is outside the printable ASCII range the reader
    /// accepts. These conditions cannot arise for a `ParsedBeam`
    /// obtained via `parse()` (which enforces them at parse time), but
    /// may arise for a `ParsedBeam` from `parse_executable()` (which
    /// permits an absent `StrT`) or constructed by other means.
    ///
    /// Round-trip property: `parse(bytes).encode()? == bytes` for a
    /// *complete* plain (non-gzip-wrapped) tooling form: no data past
    /// the declared form end, zeroed pad bytes (every modern
    /// OTP/Elixir/Gleam toolchain emits exactly that). Trailing bytes
    /// past the declared form end are custody-free: parse stops at the
    /// declared end and encode re-emits only the indexed chunks, so a
    /// form with trailing data re-encodes to the shorter indexed image.
    /// A gzip-wrapped input re-emits as its decompressed plain form,
    /// and an executable parse's selected chunk index can change the
    /// output; neither round-trips byte-for-byte.
    pub fn encode(&self) -> Result<Vec<u8>, EncodeError> {
        let chunks = self.chunks();
        encode_inner(&chunks)
    }

    /// Copy every chunk into owned storage, detaching the input borrow.
    ///
    /// Entry point for modify-and-rewrite: take `to_chunks`, edit the
    /// [`Chunk`] payloads you want to change (the caller decodes and
    /// re-encodes ETF-bearing chunks through `erly-etf`), then
    /// [`encode_chunks`]. The decoded atom table is not carried: chunk
    /// substitution works on raw payloads, and a caller that decodes an
    /// ETF-bearing chunk re-encodes it independently.
    pub fn to_chunks(&self) -> Vec<Chunk> {
        self.spans
            .iter()
            .map(|s| Chunk {
                id: s.id,
                data: self.container[s.start..s.end].to_vec(),
            })
            .collect()
    }

    /// Compute the module's MD5 identity, matching `beam_lib:md5/1` and
    /// `code:module_md5/1`.
    ///
    /// The digest covers the raw payload bytes of a fixed set of
    /// "significant" chunks present in the file (absent chunks are skipped
    /// silently). Chunks are fed into a single MD5 accumulator in the
    /// order defined by the list below; the result is identical to what
    /// `beam_lib:md5/1` returns for the same file.
    ///
    /// Chunk list (from `beam_lib:md5_chunks/0`, OTP 29,
    /// `lib/stdlib/src/beam_lib.erl:1385`):
    /// `Atom`, `AtU8`, `Code`, `StrT`, `ImpT`, `ExpT`, `FunT`, `LitT`,
    /// `Meta`, `Recs`, `DbgB`.
    ///
    /// The `FunT` chunk is fed with the `OldUniq` field zeroed in each
    /// entry (4 bytes at offset 20 within every 24-byte entry after the
    /// leading 4-byte count header); this mirrors `beam_lib:filter_funtab/1`.
    /// The zeroing matches the compiler's own digest convention: it
    /// computes the module MD5 while every `OldUniq` slot is still
    /// zero and only afterwards fills each zero slot from part of that
    /// digest (`finalize_fun_table`, `beam_asm.erl`), so a written
    /// file's `OldUniq` fields are MD5-derived, not zero. Zeroing here
    /// is what makes the digest identical on both sides of that write.
    ///
    /// The default `vsn` (the compiler inserts one when the source
    /// defines no `vsn` attribute) is derived from this same module
    /// MD5: `beam_asm:set_vsn_attribute/2` stores it as the 128-bit
    /// integer `[Number]` in the `Attr` chunk, and it retains an
    /// explicitly supplied `vsn` unchanged. So `module_md5()` and a
    /// compiler-default `vsn` agree in value: 16 raw digest bytes
    /// here, one bignum-list attribute there. An explicit `vsn` is
    /// independent of the file bytes. Callers wanting a stable
    /// module-identity digest derived from the *file* should use
    /// `module_md5`; callers wanting the `vsn` attribute should call
    /// `attributes()` and extract the `vsn` entry from the decoded
    /// attribute term (OTP writes `Attr` as a list of `{Key, Value}`
    /// tuples).
    pub fn module_md5(&self) -> [u8; 16] {
        let chunks = self.chunks();
        module_md5_from_chunks(&chunks)
    }
}

fn chunk_data_end(
    id: ChunkId,
    offset: usize,
    data_start: usize,
    size: usize,
    form_end: usize,
) -> Result<usize, BeamError> {
    let available = form_end.saturating_sub(data_start);
    data_start
        .checked_add(size)
        .filter(|&end| end <= form_end)
        .ok_or_else(|| BeamError::BadChunkSize {
            id: String::from_utf8_lossy(&id).into_owned(),
            offset,
            size,
            actual: available,
        })
}

/// Re-emit a BEAM IFF form from owned chunks.
///
/// The modify-and-rewrite companion to [`ParsedBeam::encode`]: take a parsed
/// BEAM with [`ParsedBeam::to_chunks`], edit chunk payloads in place (the
/// caller decodes and re-encodes ETF-bearing chunks through `erly-etf`), then
/// re-emit with this function. Unchanged chunks round-trip verbatim.
///
/// The same OTP-mandatory chunk gate (`Code`, `ExpT`, `ImpT`, `StrT` plus
/// an `AtU8`/`Atom` atom table), the printable-ASCII chunk-id check, and
/// the same 4 GiB overflow checks apply as [`ParsedBeam::encode`]; they
/// surface as the same [`EncodeError`] variants. Modified files are not
/// expected to byte-match the original.
pub fn encode_chunks(chunks: &[Chunk]) -> Result<Vec<u8>, EncodeError> {
    encode_inner(chunks)
}

/// Encode implementation shared by the borrowed ([`ParsedBeam::encode`]) and
/// owned ([`encode_chunks`]) paths. `BeamChunk` is private: it exists to give
/// the two chunk types one encode implementation, not to extend the public
/// surface.
fn encode_inner<C: BeamChunk>(chunks: &[C]) -> Result<Vec<u8>, EncodeError> {
    // pad_len(n): number of zero bytes needed to align n to 4 bytes.
    fn pad_len(n: usize) -> usize {
        (4 - n % 4) % 4
    }

    // Chunk ids must satisfy the same printable-ASCII contract the
    // reader enforces, so encode output and parse admission agree.
    // Checked first: a corrupted id can also hide a mandatory chunk.
    for (index, chunk) in chunks.iter().enumerate() {
        if chunk.id().iter().any(|&b| !(b' '..=b'~').contains(&b)) {
            return Err(EncodeError::NonAsciiChunkId { index });
        }
    }

    // Validate mandatory chunks before allocating anything. OTP
    // `beam_lib:mandatory_chunks/0` (`lib/stdlib/src/beam_lib.erl:1391-1392`)
    // names these four; a BEAM missing any of them is rejected on load.
    // An atom table is additionally mandatory: `beam_lib` fails with
    // `missing_chunk "Atom"` (`lib/stdlib/src/beam_lib.erl:967-972`) and
    // every reader, including [`ParsedBeam::parse`], requires one.
    for required in [b"Code", b"ExpT", b"ImpT", b"StrT"] {
        if !chunks.iter().any(|c| c.id() == *required) {
            return Err(EncodeError::MandatoryChunkMissing { id: *required });
        }
    }
    if !chunks
        .iter()
        .any(|c| c.id() == *b"AtU8" || c.id() == *b"Atom")
    {
        return Err(EncodeError::MandatoryChunkMissing { id: *b"AtU8" });
    }

    // Validate each chunk's payload fits in a u32 before doing any
    // allocation; surface the first overflow with the chunk id.
    for chunk in chunks {
        let data = chunk.data();
        if data.len() > u32::MAX as usize {
            return Err(EncodeError::ChunkSizeOverflow {
                id: chunk.id(),
                size: data.len(),
            });
        }
    }

    // form_size = 4 (b"BEAM" tag) + sum of all chunk wire bytes.
    // Use checked_add so a pathological aggregate is caught rather
    // than wrapping silently. The two `checked_add` overflow paths
    // saturate `size` at `usize::MAX` because the true total is by
    // construction not representable in `usize` (the actual figure
    // would require a wider type). The third path (`u32::try_from`)
    // reports the real `usize` total.
    let chunks_total = chunks
        .iter()
        .map(|c| {
            let data = c.data();
            8 + data.len() + pad_len(data.len())
        })
        .try_fold(0usize, |acc, n| acc.checked_add(n))
        .ok_or(EncodeError::FormSizeOverflow { size: usize::MAX })?;
    let form_size = 4usize
        .checked_add(chunks_total)
        .ok_or(EncodeError::FormSizeOverflow { size: usize::MAX })?;

    let form_size_u32 =
        u32::try_from(form_size).map_err(|_| EncodeError::FormSizeOverflow { size: form_size })?;
    let total_size = 8 + form_size;
    let mut out = Vec::with_capacity(total_size);

    // IFF header.
    out.extend_from_slice(b"FOR1");
    out.extend_from_slice(&form_size_u32.to_be_bytes());
    out.extend_from_slice(b"BEAM");

    // Chunks, in original order.
    for chunk in chunks {
        let data = chunk.data();
        // Safety: validated above that all chunk sizes fit in u32.
        let chunk_size_u32 = data.len() as u32;
        out.extend_from_slice(&chunk.id());
        out.extend_from_slice(&chunk_size_u32.to_be_bytes());
        out.extend_from_slice(data);
        let pad = pad_len(data.len());
        out.extend(std::iter::repeat_n(0u8, pad));
    }

    Ok(out)
}

/// Compute the module MD5 per `beam_lib:md5/1` from a slice of raw chunks.
///
/// Useful for callers that hold a `&[RawChunk<'_>]` directly (e.g. in
/// tests or pipeline steps that have already sliced the chunk index)
/// without constructing a full [`ParsedBeam`].
///
/// See [`ParsedBeam::module_md5`] for the full contract.
pub fn module_md5_from_chunks(chunks: &[RawChunk<'_>]) -> [u8; 16] {
    // Significant chunks in declaration order.
    // Matches OTP 29's beam_lib:md5_chunks/0 (the workspace-pinned toolchain).
    // Source: beam_lib:md5_chunks/0, lib/stdlib/src/beam_lib.erl:1385.
    const SIGNIFICANT_CHUNKS: [&[u8; 4]; 11] = [
        b"Atom", b"AtU8", b"Code", b"StrT", b"ImpT", b"ExpT", b"FunT", b"LitT", b"Meta", b"Recs",
        b"DbgB",
    ];

    let mut h = Md5::new();
    for id in &SIGNIFICANT_CHUNKS {
        if let Some(chunk) = chunks.iter().find(|c| &&c.id == id) {
            if *id == b"FunT" {
                // beam_lib:filter_funtab/1 zeroes the OldUniq field (4 bytes
                // at offset 20 within each 24-byte lambda entry) before
                // hashing. Modern OTP already writes zeros there, but old
                // BEAMs on disk may not.
                // FunT layout: <<NumLambdas:32, entries:...>>, each entry 24
                // bytes: <<Important:20/binary, OldUniq:32, ...>>.
                update_funt_md5(&mut h, chunk.data);
            } else {
                h.update(chunk.data);
            }
        }
    }
    h.finalize().into()
}

/// Feed a FunT payload into the module digest with each OldUniq field
/// replaced by zero, as `beam_lib:filter_funtab/1` does before hashing.
///
/// Layout: leading 4-byte `NumLambdas` word, then N * 24-byte entries.
/// Each entry: 20 bytes of identifying fields, 4 bytes of `OldUniq`.
/// The 4-byte header is included verbatim; only the OldUniq slots are
/// zeroed. If the payload is shorter than the declared entry count
/// allows, the trailing partial entry is passed through unchanged
/// (mirrors beam_lib's `filter_funtab_1` catch-all on tail).
fn update_funt_md5(hasher: &mut Md5, data: &[u8]) {
    if data.len() < 4 {
        hasher.update(data);
        return;
    }
    hasher.update(&data[..4]);
    let mut pos = 4;
    while pos + 24 <= data.len() {
        hasher.update(&data[pos..pos + 20]);
        hasher.update([0u8; 4]);
        pos += 24;
    }
    if pos < data.len() {
        hasher.update(&data[pos..]);
    }
}

/// Decode the atom table from the chunk index.
///
/// Prefers `AtU8` (modern, UTF-8) over the legacy `Atom` (latin-1) chunk.
/// OTP 28+ emits a long-form `AtU8` where the 32-bit count word is negative
/// when interpreted as i32 -- the absolute value is the atom count, and each
/// atom-name length uses BEAM's variable-length arg encoding rather than a
/// plain u8. See `decode_arg_val/1` in `lib/stdlib/src/beam_lib.erl`.
///
/// Returns the decoded atoms alongside an [`AtomEncoding`] tag identifying
/// which chunk supplied them. The tag is the signal a caller uses to apply
/// C BEAM's reject-on-obsolete policy: C BEAM accepts `AtU8` and rejects a
/// file whose only atom table is the legacy `Atom` chunk
/// (`BEAMFILE_READ_OBSOLETE_ATOM_TABLE` -> `PLEASE_RECOMPILE` load error).
/// erly surfaces the fact; it does not enforce the policy.
fn decode_atom_table(
    container: &[u8],
    spans: &[ChunkSpan],
) -> Result<(Vec<Atom>, AtomEncoding), BeamError> {
    // AtU8 preferred; Atom is the legacy latin-1 fallback. The preference
    // order mirrors C BEAM, which consults `UTF8_ATOM_CHUNK` first and only
    // looks at the obsolete chunk when `AtU8` is absent.
    if let Some(span) = spans.iter().find(|c| &c.id == b"AtU8") {
        Ok((
            decode_atu8(&container[span.start..span.end])?,
            AtomEncoding::Utf8,
        ))
    } else if let Some(span) = spans.iter().find(|c| &c.id == b"Atom") {
        Ok((
            decode_atom_latin1(&container[span.start..span.end])?,
            AtomEncoding::Latin1Obsolete,
        ))
    } else {
        Err(BeamError::AtomTableMissing)
    }
}

/// Decode a modern `AtU8` chunk payload into a `Vec<Atom>`.
///
/// Two on-wire layouts exist:
/// - **Classic (OTP ≤ 27):** 32-bit unsigned count, then `count` entries each
///   `<<Len:8, Name:Len/binary>>`.
/// - **Long-form (OTP 28+):** the 32-bit word is negative when cast to i32;
///   `|count| = -i32_value`, and each name length uses the BEAM
///   variable-length arg encoding from `beam_lib:decode_arg_val/1`.
fn decode_atu8(data: &[u8]) -> Result<Vec<Atom>, BeamError> {
    if data.len() < 4 {
        return Err(BeamError::AtomTableMalformed);
    }
    let raw = be_u32(data, 0);
    let signed = raw as i32;

    if signed < 0 {
        // Long-form: OTP 28+ variable-length name lengths.
        // `unsigned_abs` is safe at the i32::MIN boundary where naive
        // negation would overflow.
        let count = signed.unsigned_abs() as usize;
        decode_atu8_entries(data, 4, count, true)
    } else {
        let count = raw as usize;
        decode_atu8_entries(data, 4, count, false)
    }
}

/// Walk `count` atom entries from `data` starting at `pos`.
///
/// `long_form` controls whether name lengths use the BEAM variable-length
/// arg encoding (`true`) or a plain `u8` (`false`).
fn decode_atu8_entries(
    data: &[u8],
    mut pos: usize,
    count: usize,
    long_form: bool,
) -> Result<Vec<Atom>, BeamError> {
    // Cap pre-allocation by the input buffer length: each atom takes at
    // least one byte of length prefix, so an honest `count` cannot exceed
    // `data.len()`. This bounds an attacker-supplied count at a sane
    // size without giving up the fast path for benign inputs.
    let mut atoms = Vec::with_capacity(count.min(data.len()));
    for _ in 0..count {
        let (name_len, next_pos) = if long_form {
            decode_beam_arg_val(data, pos).ok_or(BeamError::AtomTableMalformed)?
        } else {
            if pos >= data.len() {
                return Err(BeamError::AtomTableMalformed);
            }
            (data[pos] as usize, pos + 1)
        };
        pos = next_pos;

        let end = pos
            .checked_add(name_len)
            .ok_or(BeamError::AtomTableMalformed)?;
        if end > data.len() {
            return Err(BeamError::AtomTableMalformed);
        }
        let name_bytes = &data[pos..end];
        pos = end;

        // Distinguish structural malformation (truncation, bad lengths) from
        // atom-construction failure (invalid UTF-8, name too long) by routing
        // AtomError through BadAtomConstruction rather than AtomTableMalformed.
        let atom =
            Atom::from_utf8(name_bytes).map_err(|source| BeamError::BadAtomConstruction {
                chunk: *b"AtU8",
                source,
            })?;
        atoms.push(atom);
    }
    Ok(atoms)
}

/// Decode the BEAM variable-length atom-name length encoding used in OTP 28+
/// long-form `AtU8` chunks. Returns `(length, next_pos)` or `None` on
/// truncation or an unsupported tag byte.
///
/// Encoding (from `decode_arg_val/1` in `lib/stdlib/src/beam_lib.erl`):
/// - Byte `b` with `b & 0x08 == 0`: 1-byte form, `length = (b >> 4) & 0x0F`.
/// - Byte `b` with `b & 0x10 == 0`: 2-byte form,
///   `length = ((b >> 5) << 8) | next_byte`.
///
/// Returns `None` for values >= 0x800 (>= 2048); this matches
/// `beam_lib:decode_arg_val/1`'s documented 2047-byte cap, which is
/// sufficient for any atom-name length that OTP permits. OTP caps atom
/// names at `MAX_ATOM_CHARACTERS` = 255 *Unicode characters*
/// (`erts/emulator/beam/atom.h`), with a theoretical UTF-8 byte bound
/// of `MAX_ATOM_SZ_LIMIT` = 4 * 255 = 1020 bytes; the 2047-byte cap
/// clears both.
fn decode_beam_arg_val(data: &[u8], pos: usize) -> Option<(usize, usize)> {
    let b = *data.get(pos)?;
    if b & 0x08 == 0 {
        Some(((b >> 4) as usize & 0x0F, pos + 1))
    } else if b & 0x10 == 0 {
        let next = *data.get(pos + 1)? as usize;
        let len = (((b >> 5) as usize) << 8) | next;
        Some((len, pos + 2))
    } else {
        // Unsupported form; treat as malformed.
        None
    }
}

/// Decode a legacy `Atom` chunk (latin-1 names) into a `Vec<Atom>`.
///
/// Layout is identical to classic `AtU8` but names are latin-1 encoded.
/// OTP 28+ does not emit `Atom` chunks; long-form is not expected here.
fn decode_atom_latin1(data: &[u8]) -> Result<Vec<Atom>, BeamError> {
    if data.len() < 4 {
        return Err(BeamError::AtomTableMalformed);
    }
    let count = be_u32(data, 0) as usize;
    let mut pos = 4usize;
    // Cap pre-allocation by data length, mirroring `decode_atu8_entries`:
    // a hostile count word (e.g. 0xFFFFFFFF) would otherwise drive a
    // multi-GB allocation request before the per-entry loop can detect
    // truncation. Each atom takes >= 1 byte of length prefix.
    let mut atoms = Vec::with_capacity(count.min(data.len()));
    for _ in 0..count {
        if pos >= data.len() {
            return Err(BeamError::AtomTableMalformed);
        }
        let name_len = data[pos] as usize;
        pos += 1;
        let end = pos
            .checked_add(name_len)
            .ok_or(BeamError::AtomTableMalformed)?;
        if end > data.len() {
            return Err(BeamError::AtomTableMalformed);
        }
        // Route AtomError through BadAtomConstruction (not AtomTableMalformed)
        // so callers can distinguish name-encoding failures from structural
        // byte-layout failures.
        let atom = Atom::from_latin1(&data[pos..end]).map_err(|source| {
            BeamError::BadAtomConstruction {
                chunk: *b"Atom",
                source,
            }
        })?;
        atoms.push(atom);
        pos = end;
    }
    Ok(atoms)
}

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // encode() mandatory-chunk gate
    // -----------------------------------------------------------------------

    #[test]
    fn encode_missing_strt_is_mandatory_chunk_missing() {
        // Construct a ParsedBeam with Code, ExpT, ImpT but missing StrT.
        // encode() must surface MandatoryChunkMissing { id: *b"StrT" }.
        //
        // parse() already enforces mandatory chunks, so we bypass it via the
        // test-only constructor and hand the encoder the gap.
        let payload: &[u8] = &[];
        let chunks = vec![
            RawChunk {
                id: *b"Code",
                data: payload,
            },
            RawChunk {
                id: *b"ExpT",
                data: payload,
            },
            RawChunk {
                id: *b"ImpT",
                data: payload,
            },
            // StrT intentionally absent.
        ];
        let beam = ParsedBeam::from_chunks_for_test(chunks);
        let err = beam.encode().unwrap_err();
        assert!(
            matches!(err, EncodeError::MandatoryChunkMissing { id } if &id == b"StrT"),
            "expected MandatoryChunkMissing {{ id: *b\"StrT\" }}, got: {err}"
        );
    }

    #[test]
    fn chunk_data_end_reports_bad_chunk_size_on_usize_overflow() {
        let err = chunk_data_end(*b"AtU8", 12, usize::MAX - 1, 8, usize::MAX).unwrap_err();
        assert!(
            matches!(
                err,
                BeamError::BadChunkSize {
                    ref id,
                    offset: 12,
                    size: 8,
                    actual: 1,
                } if id == "AtU8"
            ),
            "expected BadChunkSize for overflowing data_end, got: {err}"
        );
    }

    #[test]
    fn module_md5_zeroes_funt_olduniq_without_losing_partial_tail() {
        let mut data = vec![0, 0, 0, 1];
        data.extend(0u8..20);
        data.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
        data.extend_from_slice(&[0xaa, 0xbb, 0xcc]);
        let chunk = RawChunk {
            id: *b"FunT",
            data: &data,
        };

        let mut normalized = data.clone();
        normalized[24..28].fill(0);
        let expected: [u8; 16] = Md5::digest(normalized).into();

        assert_eq!(module_md5_from_chunks(&[chunk]), expected);
    }
}
