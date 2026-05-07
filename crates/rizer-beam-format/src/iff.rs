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

use crate::error::BeamError;
use rizer_symbols::Atom;

/// 4-byte ASCII chunk identifier (e.g. `*b"AtU8"`).
pub type ChunkId = [u8; 4];

/// A parsed BEAM file.
///
/// Holds the chunk index plus a pre-decoded atom table. Chunk
/// payloads are borrowed slices into the input buffer; the parsed
/// value borrows for its lifetime. The owned wrapper variant is in
/// the scope doc's open questions and lands when a consumer demands
/// it.
#[derive(Debug, Clone)]
pub struct ParsedBeam<'a> {
    chunks: Vec<RawChunk<'a>>,
    atoms: Vec<Atom>,
}

/// A single raw chunk: 4-byte id and a borrowed slice of payload
/// bytes.
#[derive(Debug, Clone)]
pub struct RawChunk<'a> {
    /// 4-byte ASCII chunk identifier.
    pub id: ChunkId,
    /// Chunk payload bytes (without the trailing 4-byte alignment
    /// pad).
    pub data: &'a [u8],
}

impl<'a> ParsedBeam<'a> {
    /// Parse a BEAM IFF form from raw bytes.
    ///
    /// Returns a [`ParsedBeam`] with chunks indexed and the atom
    /// table pre-decoded. See the scope doc for the typed errors
    /// that surface for malformed input.
    pub fn parse(_bytes: &'a [u8]) -> Result<Self, BeamError> {
        todo!("phase 2 item 7: IFF container parse + atom-table pre-decode")
    }

    /// All chunks in their on-disk order. Order matters for the
    /// atom-table chunk, which must precede anything that
    /// references atoms by index.
    pub fn chunks(&self) -> &[RawChunk<'a>] {
        &self.chunks
    }

    /// Look up the first chunk matching the given 4-byte id.
    pub fn chunk(&self, id: &ChunkId) -> Option<&RawChunk<'a>> {
        self.chunks.iter().find(|c| &c.id == id)
    }

    /// Pre-decoded atom table, indexed 1-based per OTP convention
    /// (`atoms()[i - 1]` returns the atom referenced by chunk-level
    /// index `i`).
    pub fn atoms(&self) -> &[Atom] {
        &self.atoms
    }

    /// Re-emit a BEAM file from the parsed value.
    ///
    /// Chunks the parser decoded structurally re-encode from their
    /// structural form; opaque chunks re-emit their borrowed bytes
    /// verbatim. Padding bytes are zero; chunk order is preserved
    /// from the original.
    pub fn encode(&self) -> Vec<u8> {
        todo!("phase 2 item 8: IFF re-emit encoder + round-trip property test")
    }
}
