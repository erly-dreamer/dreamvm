use std::path::PathBuf;

/// All errors the eprof reader can produce.
///
/// The `Io` variant uses `std::io::Error` (not `ErrorKind`) so the
/// underlying OS diagnostic is preserved. `PartialEq` is not
/// derived because `std::io::Error` does not implement it.
#[derive(Debug, thiserror::Error)]
pub enum EprofError {
    /// Filesystem read failed.
    #[error("filesystem read of {path:?} failed: {source}")]
    Io {
        /// The path the reader attempted.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// The file shape did not match either Procs or Total mode
    /// (e.g. missing column header, missing Total row, ragged
    /// columns). The parser surfaces what line confused it.
    #[error("malformed eprof block at line {line}: {detail}")]
    Malformed {
        /// 1-based line locating the failure: the offending line when
        /// one exists, otherwise the nearest preceding context line
        /// (e.g. the process header when input ends mid-block, or the
        /// bottom separator when the Total row is missing).
        line: usize,
        /// Human-readable description of what was expected vs. found.
        detail: String,
    },

    /// A row's numeric column did not parse.
    #[error("invalid number in line {line} column `{column}`: {value:?}")]
    InvalidNumber {
        /// 1-based line number of the offending row.
        line: usize,
        /// Column name (`calls`, `pct`, `time_us`, `uS/CALLS`,
        /// `pct_of_total`, `Total:calls`, `Total:time_us`,
        /// `Total:uS/CALLS`).
        column: &'static str,
        /// The token the parser tried to interpret.
        value: String,
    },

    /// An MFA string did not match `module:function/arity`.
    #[error("invalid MFA at line {line}: {value:?}")]
    InvalidMfa {
        /// 1-based line number of the offending row.
        line: usize,
        /// The raw MFA token the parser saw.
        value: String,
    },

    /// A pid string did not match `<N.N.N>`.
    #[error("invalid pid at line {line}: {value:?}")]
    InvalidPid {
        /// 1-based line number of the offending row.
        line: usize,
        /// The raw pid token the parser saw.
        value: String,
    },
}
