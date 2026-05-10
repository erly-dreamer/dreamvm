//! Read-only parser for OTP eprof analysis text files.
//!
//! `eprof` is OTP's call-time profiler. It instruments the runtime
//! via `erlang:trace_pattern(_, _, [call_time])` and accumulates
//! per-MFA call counts and total time spent inside each function.
//! The `analyze/1,2` API formats the accumulated data as a
//! human-readable text table (per-process or total-aggregated) to
//! stdout and, when an `eprof:log/1` file is open, to that file.
//! This crate parses the file shape.
//!
//! Layer 3 composition crate. [`parse`] is sans-io; [`open`] uses
//! `std::fs` synchronously. No tokio, no async-std, no salsa.
//!
//! See `docs/crates/rizer-eprof.md` for the full scope, format
//! details, and trust model.
//!
//! ## Quick start
//!
//! ```no_run
//! let analysis = rizer_eprof::open("eprof.log").unwrap();
//! println!("mode: {:?}", analysis.mode());
//! for proc in analysis.processes() {
//!     println!("pid: {:?}, calls: {}", proc.pid(), proc.total().calls);
//! }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod parse;
mod types;

pub use error::EprofError;
pub use types::{
    EprofAnalysis, EprofMfa, EprofMode, EprofPid, EprofProcess, EprofRow, EprofTotalRow,
};

use std::path::Path;

/// Open an eprof analysis text file. Returns a typed
/// [`EprofAnalysis`] holding the path and the parsed processes.
///
/// Maps `std::io::Error` -> [`EprofError::Io`]. The parse path
/// is the same as [`parse`].
pub fn open(path: impl AsRef<Path>) -> Result<EprofAnalysis, EprofError> {
    let path = path.as_ref().to_path_buf();
    let text = std::fs::read_to_string(&path).map_err(|source| EprofError::Io {
        path: path.clone(),
        source,
    })?;
    let mut analysis = parse(&text)?;
    analysis.path = Some(path);
    Ok(analysis)
}

/// Parse eprof analysis text (sans-io). Same parse path [`open`]
/// uses.
///
/// ## Mode detection
///
/// - Empty input -> `EprofAnalysis { mode: Procs, processes: [] }`.
/// - First non-blank line starts with `****** Process ` -> Procs mode.
/// - First non-blank line starts with `FUNCTION` -> Total mode.
/// - Otherwise -> [`EprofError::Malformed`].
pub fn parse(text: &str) -> Result<EprofAnalysis, EprofError> {
    parse::parse_text(text)
}
