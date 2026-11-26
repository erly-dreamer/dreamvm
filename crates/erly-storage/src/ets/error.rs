//! Error type for ETS snapshot parsing.

use std::path::PathBuf;

use thiserror::Error;

use crate::ets::types::EtsExtendedInfo;

/// Errors returned by [`crate::ets::open`], [`crate::ets::parse`],
/// [`crate::ets::encode_snapshot`], and [`crate::ets::write_snapshot`].
#[derive(Debug, Error)]
pub enum EtsSnapshotError {
    /// Filesystem read failed.
    #[error("filesystem read of {path:?} failed: {source}")]
    Io {
        /// The path that could not be read.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// disk_log framing layer rejected the bytes.
    #[error("disk_log framing error: {0}")]
    DiskLog(#[source] crate::disk_log::DiskLogError),

    /// ETF decode of an item failed.
    #[error("ETF decode of item {item_index} failed: {source}")]
    Etf {
        /// Zero-based index of the item whose ETF payload could not be decoded.
        item_index: usize,
        /// Underlying ETF decode error.
        #[source]
        source: erly_etf::DecodeError,
    },

    /// Header item missing or wrong shape (not a tuple, an element is not a
    /// 2-tuple, a key is not an atom, etc.).
    #[error("invalid header item: {detail}")]
    InvalidHeader {
        /// Human-readable description of what was wrong.
        detail: String,
    },

    /// Header missing one of the mandatory keys
    /// (`name`, `type`, `protection`, `named_table`, `keypos`, `size`).
    #[error("header missing mandatory key `{key}`")]
    MissingHeaderKey {
        /// The name of the mandatory key that was absent.
        key: &'static str,
    },

    /// File-format major version is greater than 1 (newer than this reader
    /// supports). Matches the `unsupported_file_version` error OTP's default
    /// `file2tab` restore raises after reading the long `major_version` /
    /// `minor_version` header keys, which is the lookup this reader mirrors;
    /// OTP's `verify` mode reads the short `major` / `minor` keys instead.
    #[error("unsupported file version: major={major}, minor={minor}")]
    UnsupportedVersion {
        /// Observed major version.
        major: u32,
        /// Observed minor version.
        minor: u32,
    },

    /// Trailer item present but its shape is invalid (not the expected
    /// `['$end_of_table', InfoList]` cons).
    #[error("invalid trailer: {detail}")]
    InvalidTrailer {
        /// Human-readable description of what was wrong with the trailer.
        detail: String,
    },

    /// File declared `extended_info != []` but the trailer is missing.
    #[error("expected trailer item for extended_info={extended_info:?} but file ended")]
    MissingTrailer {
        /// The `extended_info` value that required a trailer.
        extended_info: Vec<EtsExtendedInfo>,
    },

    /// Object supplied to [`crate::ets::encode_snapshot`] does not satisfy
    /// ETS table object preconditions (must be a tuple with arity `>= keypos`).
    #[error("invalid object at index {index}: {detail}")]
    InvalidObject {
        /// Zero-based index of the invalid object.
        index: usize,
        /// Human-readable description of what was wrong.
        detail: String,
    },
}

impl From<crate::disk_log::DiskLogError> for EtsSnapshotError {
    fn from(e: crate::disk_log::DiskLogError) -> Self {
        EtsSnapshotError::DiskLog(e)
    }
}
