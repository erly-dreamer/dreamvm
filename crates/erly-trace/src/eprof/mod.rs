//! Parse OTP eprof analysis text into typed per-process and aggregate
//! timing rows.
//!
//! `eprof` is Erlang/OTP's call-time profiler. The `eprof:analyze/1,2`
//! API formats the accumulated per-function call counts and accrued
//! time as a text table (one block per process, or a single aggregated
//! block) to stdout or to a log file opened with `eprof:log/1`. This
//! crate reads that text back into typed rows.
//!
//! ## Quick start
//!
//! ```
//! let text = "\
//! ****** Process <0.10.0> -- 100.00 % of profiled time ***
//! FUNCTION         CALLS        %   TIME  [uS / CALLS]
//! --------         -----   -------    ----  [----------]
//! lists:seq/2          1       0.00       0  [      0.00]
//! lists:foldl/3        1       0.00       0  [      0.00]
//! --------         -----   -------    ----  [----------]
//! Total:               2     100.00%       0  [      0.00]
//! ";
//!
//! let analysis = erly_trace::eprof::parse(text).unwrap();
//! assert_eq!(analysis.processes().len(), 1);
//!
//! let proc = &analysis.processes()[0];
//! assert_eq!(proc.rows().len(), 2);
//! assert_eq!(proc.rows()[0].calls, 1);
//! assert_eq!(proc.total().calls, 2);
//! ```
//!
//! ## Background
//!
//! If you are coming from Rust and have not used eprof: it is one of
//! Erlang's three built-in profilers. `fprof` writes a binary trace
//! file, `cprof` only bumps per-function counters, and `eprof` records
//! both call counts and accrued time per function and then prints a
//! text report. The report has two modes: `procs` (one block per
//! process, each prefixed with `****** Process <pid> -- <pct> % of
//! profiled time ***`) and `total` (a single aggregated block with no
//! per-process headers). This crate parses both.
//!
//! ## Main entry points
//!
//! - [`parse`] - decode eprof analysis text (sans-io). The core entry
//!   point; takes the file contents as a `&str`.
//! - [`open`] - convenience wrapper that reads a file via `std::fs`
//!   and then calls [`parse`].
//! - [`probe`] - cheap byte-level check for whether a slice looks like
//!   eprof output. Useful when routing bytes between several erly
//!   format decoders.
//! - [`EprofAnalysis`] - the typed result: the detected mode plus one
//!   [`EprofProcess`] per block.
//! - [`EprofError`] - typed errors for each failure mode (I/O read
//!   failure, malformed block, bad number, bad MFA, bad pid).
//!
//! ## Related crates
//!
//! - [`erly_symbols`] - the [`Atom`], [`Pid`], and [`Mfa`] identity types
//!   embedded in the parsed result, all re-exported here.
//! - `erly-inspect` - runtime clients (eprof blocking and tokio)
//!   that drive `eprof:start_profiling/2`, `stop_profiling/0`,
//!   `analyze/2`, and `log/1` over a dist connection, then feed the
//!   captured log text through this parser.
//! - [`crate::fprof`], [`crate::cprof`] - sibling decoders for the
//!   other two Erlang profilers' output formats.
//!
//! ## Runtime stance and limitations
//!
//! Read-only and pure: no sockets, no runtime, no threads, no logging.
//! [`parse`] is sans-io; [`open`] uses `std::fs` synchronously. The
//! parser is line-oriented and tail-anchored, so it handles any column
//! width and any amount of internal padding without column-position
//! math.
//!
//! The parser decodes single-quoted atom escapes the way OTP's
//! `io_lib` writes them, so quoted module or function atoms
//! (including Unicode) round-trip correctly. Pids in eprof text lose
//! the node atom; [`EprofPid::with_node`] builds a
//! [`erly_symbols::Pid`] from one, but the result is a placeholder
//! identity: creation is zero and the printed node index is dropped,
//! so it need not be the original full pid.
//!
//! The `serde` feature (off by default) adds `Serialize` and
//! `Deserialize` derives on the public types.

mod error;
mod parse;
mod types;

pub use error::EprofError;
pub use types::{EprofAnalysis, EprofMode, EprofPid, EprofProcess, EprofRow, EprofTotalRow};

// Re-export the identity types carried by public fields and signatures
// (`EprofRow::mfa`, `EprofPid::with_node`) so callers need no direct
// `erly-symbols` dependency.
pub use erly_symbols::{Atom, Mfa, Pid};

use std::path::Path;

/// Return `true` if `bytes` looks like an OTP eprof analysis file.
///
/// Two conditions:
///
/// 1. `bytes` is valid UTF-8 (eprof always writes UTF-8). The whole
///    slice is validated before any structural look.
/// 2. The first non-blank line starts with `"****** Process "` (Procs
///    mode) or `"FUNCTION"` (Total mode). Only that line is read.
///
/// So the structural check is bounded to the first non-blank line and
/// allocates nothing, while the UTF-8 validation above it always
/// covers the whole input.
///
/// False negatives on edge inputs (such as a truncated file with no
/// column header yet) are acceptable. This function never panics, even
/// on empty input.
pub fn probe(bytes: &[u8]) -> bool {
    // Reject non-UTF-8 immediately -- eprof always writes UTF-8.
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    // Find the first non-blank line and check for either mode sentinel.
    text.lines()
        .find(|l| !l.trim().is_empty())
        .map(|l| {
            let t = l.trim_start();
            t.starts_with("****** Process ") || t.starts_with("FUNCTION")
        })
        .unwrap_or(false)
}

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

/// Parse eprof analysis text (sans-io). Same parse path as [`open`].
///
/// # Mode detection
///
/// - Empty input yields an [`EprofAnalysis`] in Procs mode with no
///   processes.
/// - First non-blank line starts with `****** Process ` -> Procs mode.
/// - First non-blank line starts with `FUNCTION` -> Total mode.
/// - Otherwise -> [`EprofError::Malformed`].
pub fn parse(text: &str) -> Result<EprofAnalysis, EprofError> {
    parse::parse_text(text)
}
