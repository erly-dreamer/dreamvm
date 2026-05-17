//! Error type for rizer-xref.

use rizer_beam_format::ChunkId;
use rizer_symbols::Atom;

/// Errors that can arise during cross-reference analysis.
#[derive(Debug, thiserror::Error)]
pub enum XrefError {
    /// A required chunk (ExpT or ImpT) was missing from a supplied
    /// beam-format module. In practice the beam-format parse gate
    /// already enforces ExpT and ImpT, so this surfaces for any
    /// additional optional chunk the analyser needs.
    #[error("module {module}: missing chunk {}", chunk_id_str(.chunk))]
    MissingChunk {
        /// Module the chunk was expected in.
        module: Atom,
        /// 4-byte chunk ID that was absent.
        chunk: ChunkId,
    },

    /// An analysed module declared the same function twice in its export
    /// table. xref tolerates this in OTP because `beam_lib` deduplicates;
    /// we surface it as a typed error so consumers can decide whether to
    /// abort or dedupe.
    #[error("module {module}: duplicate export {function}/{arity}")]
    DuplicateExport {
        /// Module containing the duplicate export.
        module: Atom,
        /// Duplicated function name.
        function: Atom,
        /// Duplicated arity.
        arity: i32,
    },

    /// `-deprecated(...)` attribute body did not match a recognised shape.
    #[error("module {module}: bad -deprecated attribute: {detail}")]
    BadDeprecatedAttribute {
        /// Module whose `-deprecated` attribute had an unrecognised shape.
        module: Atom,
        /// Human-readable description of the bad shape.
        detail: String,
    },

    /// The `Attr` chunk was present but its ETF content could not be decoded.
    ///
    /// This surfaces when `rizer-beam-format`'s `ParsedBeam::attributes()`
    /// returns `Some(Err(_))` -- the chunk exists on disk but is not a
    /// valid ETF term. A format-layer error this deep is not recoverable
    /// by the analysis layer; the module's deprecation information is
    /// unavailable.
    #[error("module {module}: Attr chunk present but could not be decoded: {detail}")]
    MalformedAttrChunk {
        /// Module whose Attr chunk could not be decoded.
        module: Atom,
        /// Human-readable description of the decode error.
        detail: String,
    },
}

fn chunk_id_str(id: &ChunkId) -> String {
    String::from_utf8_lossy(id).into_owned()
}
