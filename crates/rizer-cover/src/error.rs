//! Error type for `.coverdata` parsing.

use std::path::PathBuf;

/// Errors surfaced by the rizer-cover parser.
#[derive(Debug, thiserror::Error)]
pub enum CoverError {
    /// Filesystem read failed (only emitted by [`crate::open`]).
    #[error("cover I/O at {path}: {source}", path = path.display())]
    Io {
        /// Path the failing read targeted.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// The 1-byte-prefix framing was malformed: the file ended before
    /// a blob it had announced; the `{'$size', N}` indirection
    /// pointed past EOF; or the blob bytes ran past the input.
    #[error("cover framing error at byte offset {offset}: {detail}")]
    Framing {
        /// Byte offset (relative to the input slice) where the
        /// framing problem was detected. Useful for diagnosing
        /// hand-built or truncated inputs.
        offset: usize,
        /// Human-readable description of the framing problem.
        detail: String,
    },

    /// ETF decode failed for an item's payload.
    #[error("cover ETF decode at item {item_index}: {source}")]
    Etf {
        /// Zero-based item index in the file (counts both `FileDecl`
        /// and bump items, in order). The first item is index `0`.
        item_index: usize,
        /// Underlying ETF decode error from rizer-etf.
        #[source]
        source: rizer_etf::DecodeError,
    },

    /// An item's decoded term did not match either expected shape
    /// (`{file, Module, FilePath}` or `{#bump{...}, Count}`). Includes
    /// the case where the inner record tag is not the atom `bump`.
    #[error("unrecognised cover item shape at item {item_index}: {detail}")]
    InvalidItemShape {
        /// Zero-based item index in the file.
        item_index: usize,
        /// Description of what shape was actually decoded.
        detail: String,
    },

    /// A field that should have been a non-negative integer fitting
    /// the destination type was missing, negative, or out of range.
    #[error("invalid integer in {field}: {detail}")]
    InvalidInteger {
        /// Symbolic field name (e.g. `"bump.line"`, `"bump.count"`).
        field: &'static str,
        /// Description of the value that failed the conversion.
        detail: String,
    },
}
