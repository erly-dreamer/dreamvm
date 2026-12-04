//! BEAM file parse, decode, and encode errors.
//!
//! Every malformed byte sequence surfaces here as a typed value;
//! no `panic!` is used on user input.

use std::fmt;

/// Errors returned by [`crate::ParsedBeam::parse`] and the
/// structural chunk decoders.
#[derive(Debug, Clone)]
pub enum BeamError {
    /// Input was shorter than the format required at the given
    /// offset; `needed` further bytes were expected.
    Truncated {
        /// Byte offset at which truncation was detected.
        offset: usize,
        /// Bytes needed beyond what was available.
        needed: usize,
    },
    /// The leading `FOR1 / size / BEAM` IFF header was missing or
    /// did not match.
    InvalidMagic,
    /// The form-size header named a FORM length the input cannot
    /// hold. The IFF form length is authoritative for this parser: it
    /// bounds the form at the declared end and silently ignores
    /// trailing bytes past it (some toolchains pad beyond the declared
    /// form end). This variant is returned when the declared size plus
    /// the 8-byte `FOR1`+size header exceeds `actual` (the file is
    /// genuinely truncated), or when the declared size is not a valid
    /// form length for the input at all (a complete 12-byte header
    /// declaring zero bytes, or an executable FORM length outside the
    /// representable range). OTP `beam_lib` by contrast binds the
    /// header size without using it and scans chunk positions to end
    /// of file, so the declared-end bound is a local admission policy,
    /// not a `beam_lib` behaviour.
    BadFormSize {
        /// Bytes the form-size header named (excludes the FOR1+size
        /// pair itself per IFF convention).
        declared: usize,
        /// Total bytes actually present in the input buffer.
        actual: usize,
    },
    /// A chunk header carried bytes outside the printable ASCII range
    /// (`' '..='~'`, covering control bytes and non-ASCII bytes alike)
    /// at the given offset. BEAM chunk ids are always printable ASCII.
    NonAsciiChunkId {
        /// Byte offset of the chunk header whose id carried a byte
        /// outside that printable range.
        offset: usize,
    },
    /// A chunk's declared size would extend past the form's stated
    /// extent.
    BadChunkSize {
        /// Chunk id as text (lossy conversion for the error
        /// message).
        id: String,
        /// Byte offset of the chunk header.
        offset: usize,
        /// Size declared by the chunk header.
        size: usize,
        /// Bytes actually available from the chunk data start to the
        /// form end.
        actual: usize,
    },
    /// Neither the modern `AtU8` nor the legacy `Atom` chunk was
    /// present. Atoms are required by every real BEAM and absence
    /// signals a stripped or malformed file.
    AtomTableMissing,
    /// The atom table chunk was present but its byte layout was
    /// structurally invalid (truncated payload, bad atom-name length,
    /// bounds overflow in entry walk, etc.).
    AtomTableMalformed,
    /// An index-table chunk (`ExpT`, `ImpT`, or `LocT`) was present but
    /// its byte layout was structurally invalid: the count word was
    /// missing, or the declared entry count ran past the payload end
    /// (each entry is a fixed 12-byte `<<I1:32, I2:32, I3:32>>` triple).
    /// Distinct from [`Self::AtomTableMalformed`], which covers the atom
    /// table proper and out-of-range atom-index resolution.
    IndexTableMalformed,
    /// An atom name in the table failed construction: invalid
    /// UTF-8 for an `AtU8` chunk, or a name that exceeds the
    /// atom-length cap imposed by `erly-symbols`.
    BadAtomConstruction {
        /// Chunk id whose payload triggered the failure.
        chunk: [u8; 4],
        /// Underlying atom-construction error.
        source: erly_symbols::AtomError,
    },
    /// One of the OTP-mandatory chunks (`Code`, `ExpT`, `ImpT`,
    /// `StrT`) was not present.
    MandatoryChunkMissing {
        /// Chunk id that was missing.
        id: [u8; 4],
    },
    /// Decoding an ETF-bearing chunk payload failed. Wraps the
    /// underlying ETF decode error with the chunk that carried it.
    EtfDecode {
        /// Chunk id whose payload failed to decode.
        chunk: [u8; 4],
        /// Underlying ETF decoder error.
        source: erly_etf::DecodeError,
    },
    /// `flate2` decompression of a compressed payload failed: the
    /// zlib-compressed `LitT` literal table (OTP <= 27, `chunk` is
    /// `LitT`), or a gzip-wrapped full `.beam` stream (`0x1f 0x8b`;
    /// `chunk` is then `BEAM`). Both require the `deflate` feature;
    /// without it either compressed path returns this variant with an
    /// `Unsupported` error. The underlying `io::Error` from the
    /// decompressor is preserved as the error source via `Arc` so the
    /// enum remains `Clone` (`io::Error` is not `Clone`).
    Decompress {
        /// Chunk id whose payload could not be decompressed.
        chunk: [u8; 4],
        /// Underlying decompressor I/O error.
        source: std::sync::Arc<std::io::Error>,
    },
    /// A chunk payload had an unexpected term shape, e.g. a
    /// `Dbgi` payload that did not match `{debug_info_v1, Backend,
    /// Data}`.
    UnexpectedTermShape {
        /// Chunk id whose payload had the unexpected shape.
        chunk: [u8; 4],
        /// Free-text detail; intended for diagnostics, not for
        /// match arms.
        detail: String,
    },
    /// A `tag_a` file-index in the Line chunk's item stream referenced a
    /// filename slot beyond the declared `num_fnames`. Wire indices are
    /// 0-based over `[source | Fnames]`; valid range is `0..=num_fnames`
    /// (0 is the module source). A value past that would index `files`
    /// (via [`crate::LineFile::Named`]) out of bounds.
    LineFileIndexOutOfRange {
        /// Wire `tag_a` value that was out of range.
        wire_index: u32,
        /// Number of filenames declared in the Line chunk header.
        num_fnames: u32,
    },
    /// Decoding an OTP 29 `"Recs"` native-record metadata chunk failed.
    RecsChunk(crate::recs::RecsChunkError),
    /// Decoding an OTP 28/29 `"DbgB"` BEAM debug-info chunk failed.
    DbgBChunk(crate::dbgb::DebugInfoChunkError),
}

/// Errors returned by [`crate::ParsedBeam::encode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EncodeError {
    /// The computed IFF form size exceeded the 4 GiB `u32::MAX`
    /// limit. BEAM files this large are not representable in the
    /// IFF wire format.
    FormSizeOverflow {
        /// Computed form size (in bytes) that overflowed `u32::MAX`.
        ///
        /// If the aggregate sum itself overflows `usize` (only
        /// reachable via a pathological chunk list whose total
        /// would not fit in 64-bit on 64-bit targets), this field
        /// is saturated to `usize::MAX` as a sentinel; the true
        /// total is by construction not representable in `usize`.
        size: usize,
    },
    /// A single chunk's payload length exceeded `u32::MAX`. BEAM
    /// chunk sizes are stored as 32-bit big-endian values.
    ChunkSizeOverflow {
        /// Chunk id of the oversized chunk.
        id: crate::iff::ChunkId,
        /// Payload length (in bytes) that overflowed `u32::MAX`.
        size: usize,
    },
    /// A mandatory chunk (`Code`, `ExpT`, `ImpT`, `StrT`, or the atom
    /// table `AtU8`/`Atom`) was not present in the chunk list. The four
    /// named chunks come from `beam_lib:mandatory_chunks/0` (OTP
    /// `lib/stdlib/src/beam_lib.erl:1391-1392`); the atom table is
    /// additionally required by `beam_lib` itself (`missing_chunk
    /// "Atom"`, `lib/stdlib/src/beam_lib.erl:967-972`) and by every
    /// loader. Emitting a BEAM without one of them produces a file that
    /// is rejected on load.
    MandatoryChunkMissing {
        /// The 4-byte id of the missing mandatory chunk. For a missing
        /// atom table this is `AtU8` (either atom-table chunk satisfies
        /// the gate).
        id: crate::iff::ChunkId,
    },
    /// A chunk carried a 4-byte id outside the printable ASCII range
    /// the reader accepts (`crate::ParsedBeam::parse` rejects such ids
    /// with [`BeamError::NonAsciiChunkId`]); emitting it would produce
    /// a file this crate's own reader refuses.
    NonAsciiChunkId {
        /// Index of the offending chunk in the encoded chunk list.
        index: usize,
    },
}

impl fmt::Display for BeamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated { offset, needed } => {
                write!(
                    f,
                    "truncated input at offset {offset}: {needed} more byte(s) needed"
                )
            }
            Self::InvalidMagic => f.write_str("not a BEAM file (FOR1/BEAM magic missing)"),
            Self::BadFormSize { declared, actual } => {
                let needed = declared.saturating_add(8);
                if needed > *actual {
                    write!(
                        f,
                        "form needs {needed} bytes (8-byte IFF header plus declared form size {declared}) but input has {actual} bytes"
                    )
                } else {
                    write!(
                        f,
                        "declared form size {declared} is not a valid form length for {actual} bytes of input"
                    )
                }
            }
            Self::NonAsciiChunkId { offset } => {
                write!(f, "non-printable chunk id at offset {offset}")
            }
            Self::BadChunkSize {
                id,
                offset,
                size,
                actual,
            } => {
                write!(
                    f,
                    "chunk {id:?} at offset {offset} declares size {size} but only {actual} bytes available"
                )
            }
            Self::AtomTableMissing => f.write_str("BEAM has neither an AtU8 nor an Atom chunk"),
            Self::AtomTableMalformed => {
                f.write_str("atom table payload was structurally malformed")
            }
            Self::IndexTableMalformed => {
                f.write_str("index table (ExpT/ImpT/LocT) payload was structurally malformed")
            }
            Self::BadAtomConstruction { chunk, source } => {
                write!(
                    f,
                    "atom construction in chunk {:?} failed: {source}",
                    String::from_utf8_lossy(chunk)
                )
            }
            Self::MandatoryChunkMissing { id } => {
                write!(
                    f,
                    "mandatory chunk {:?} missing",
                    String::from_utf8_lossy(id)
                )
            }
            Self::EtfDecode { chunk, source } => {
                write!(
                    f,
                    "ETF decode in chunk {:?} failed: {source}",
                    String::from_utf8_lossy(chunk)
                )
            }
            Self::Decompress { chunk, source } => {
                write!(
                    f,
                    "decompression in chunk {:?} failed: {source}",
                    String::from_utf8_lossy(chunk)
                )
            }
            Self::UnexpectedTermShape { chunk, detail } => {
                write!(
                    f,
                    "unexpected term shape in chunk {:?}: {detail}",
                    String::from_utf8_lossy(chunk)
                )
            }
            Self::LineFileIndexOutOfRange {
                wire_index,
                num_fnames,
            } => {
                write!(
                    f,
                    "Line chunk tag_a wire index {wire_index} out of range: \
                     declared num_fnames={num_fnames} (valid: 0..={num_fnames})"
                )
            }
            Self::RecsChunk(source) => write!(f, "malformed Recs chunk: {source}"),
            Self::DbgBChunk(source) => write!(f, "malformed DbgB chunk: {source}"),
        }
    }
}

impl std::error::Error for BeamError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::EtfDecode { source, .. } => Some(source),
            Self::BadAtomConstruction { source, .. } => Some(source),
            Self::Decompress { source, .. } => Some(source.as_ref()),
            Self::RecsChunk(source) => Some(source),
            Self::DbgBChunk(source) => Some(source),
            _ => None,
        }
    }
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FormSizeOverflow { size } => {
                write!(
                    f,
                    "BEAM form size {size} exceeds u32::MAX (4 GiB) -- not representable in IFF"
                )
            }
            Self::ChunkSizeOverflow { id, size } => {
                write!(
                    f,
                    "chunk {:?} payload size {size} exceeds u32::MAX -- not representable in IFF",
                    String::from_utf8_lossy(id)
                )
            }
            Self::MandatoryChunkMissing { id } => {
                write!(
                    f,
                    "mandatory chunk {:?} missing -- beam_lib will reject this file",
                    String::from_utf8_lossy(id)
                )
            }
            Self::NonAsciiChunkId { index } => {
                write!(
                    f,
                    "chunk at index {index} carries a non-printable chunk id"
                )
            }
        }
    }
}

impl std::error::Error for EncodeError {}
