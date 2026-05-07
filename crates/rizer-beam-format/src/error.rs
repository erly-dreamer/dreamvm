//! BEAM file parse and decode errors.
//!
//! No `panic!` on user input; every malformed byte sequence surfaces
//! here. See the scope doc's "Out of scope" section for the cases
//! we reject by design (whole-file gzip wrapper, encrypted-Dbgi
//! decryption, bytecode opcode decoding).

use std::fmt;

/// Errors returned by [`crate::ParsedBeam::parse`] and the
/// structural chunk decoders.
#[derive(Debug, Clone, PartialEq, Eq)]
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
    /// The form-size header named more bytes than the input
    /// contained. The IFF form length is authoritative; trailing
    /// bytes after the form size are also rejected through this
    /// variant when `declared` is the larger of the two.
    BadFormSize {
        /// Bytes the form-size header named (excludes the FOR1+size
        /// pair itself per IFF convention).
        declared: usize,
        /// Total bytes actually present in the input buffer.
        actual: usize,
    },
    /// A chunk header carried bytes outside the printable ASCII range
    /// at the given offset. BEAM chunk ids are always ASCII.
    NonAsciiChunkId {
        /// Byte offset of the chunk header that carried the
        /// non-ASCII id.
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
    },
    /// Neither the modern `AtU8` nor the legacy `Atom` chunk was
    /// present. Atoms are required by every real BEAM and absence
    /// signals a stripped or malformed file.
    AtomTableMissing,
    /// The atom table chunk was present but its bytes did not
    /// decode (truncated payload, bad atom-name length, invalid
    /// UTF-8 in `AtU8`, etc.).
    AtomTableMalformed,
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
        source: rizer_etf::DecodeError,
    },
    /// Atom construction failed during chunk decoding (length cap
    /// exceeded or invalid encoding for the chunk's expected
    /// encoding).
    AtomConstruction {
        /// Chunk id whose payload caused the failed construction.
        chunk: [u8; 4],
        /// Underlying atom-construction error.
        source: rizer_symbols::AtomError,
    },
    /// `flate2` decompression of a compressed payload (today, only
    /// `LitT` from OTP <= 27) failed.
    Decompress {
        /// Chunk id whose payload could not be decompressed.
        chunk: [u8; 4],
        /// Decompressor error message.
        message: String,
    },
    /// A chunk payload had an unexpected term shape -- e.g., a
    /// `Dbgi` payload that did not match `{debug_info_v1, Backend,
    /// Data}`.
    UnexpectedTermShape {
        /// Chunk id whose payload had the unexpected shape.
        chunk: [u8; 4],
        /// Free-text detail; intended for diagnostics, not for
        /// match arms.
        detail: String,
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
                write!(
                    f,
                    "form size {declared} exceeds actual input length {actual}"
                )
            }
            Self::NonAsciiChunkId { offset } => {
                write!(f, "non-ASCII chunk id at offset {offset}")
            }
            Self::BadChunkSize { id, offset, size } => {
                write!(
                    f,
                    "chunk {id:?} at offset {offset} declares oversized payload {size}"
                )
            }
            Self::AtomTableMissing => f.write_str("BEAM has neither an AtU8 nor an Atom chunk"),
            Self::AtomTableMalformed => f.write_str("atom table payload was malformed"),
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
            Self::AtomConstruction { chunk, source } => {
                write!(
                    f,
                    "atom construction in chunk {:?} failed: {source}",
                    String::from_utf8_lossy(chunk)
                )
            }
            Self::Decompress { chunk, message } => {
                write!(
                    f,
                    "decompression in chunk {:?} failed: {message}",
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
        }
    }
}

impl std::error::Error for BeamError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::EtfDecode { source, .. } => Some(source),
            Self::AtomConstruction { source, .. } => Some(source),
            _ => None,
        }
    }
}
