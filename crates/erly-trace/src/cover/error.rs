//! Error type for `.coverdata` parsing.

use std::path::PathBuf;

/// Errors surfaced by the coverage parser.
#[derive(Debug, thiserror::Error)]
pub enum CoverError {
    /// Filesystem read failed (only emitted by [`crate::cover::open`]).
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
        /// Underlying ETF decode error from erly-etf.
        #[source]
        source: erly_etf::DecodeError,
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

    /// The input contains an OTP 26 `{Module, Clauses}` clause-data
    /// item, a third on-disk shape OTP 26's `cover.erl` wrote
    /// alongside the `{file, ...}` and `{#bump{...}, Count}` shapes,
    /// backed by `COLLECTION_CLAUSE_TABLE`. OTP 27 removed both the
    /// write and the matching `cover:import/1` case; OTP 27+
    /// `cover:import/1` itself crashes with `case_clause` on
    /// OTP 26 files (`do_import_to_table/4` has no arm for the
    /// legacy shape). This parser matches OTP's upstream
    /// breaking-change decision and surfaces this typed error
    /// rather than parsing the legacy shape.
    ///
    /// Callers needing OTP 26 coverage data must run them through
    /// `cover:export/2` on OTP 26 itself; this parser does not
    /// bridge the format.
    #[error(
        "cover item {item_index} is an OTP 26 clause-data shape ({{Module, Clauses}}); \
         OTP 27 removed support and so does this parser"
    )]
    Otp26ClauseDataNotSupported {
        /// Zero-based item index in the file.
        item_index: usize,
    },
}
