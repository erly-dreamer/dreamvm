//! Read-only decoder for the structured term returned by OTP's
//! `cprof:analyse/0,1,2`.
//!
//! `cprof` is OTP's call-count profiler. Unlike `eprof` (text file) and
//! `fprof` (binary trace file), cprof returns its result in-process as
//! an Erlang term. To consume it post-mortem, callers serialise the term
//! via `term_to_binary/1` and persist the bytes; this crate decodes
//! those bytes into typed [`CprofAnalysis`] values.
//!
//! Layer 3 composition crate. [`parse_bytes`] is sans-io; [`parse_term`]
//! is pure. No tokio, no async-std, no salsa (ADR 0002 / 0003).
//!
//! See `docs/crates/erly-cprof.md` for the full scope, format details,
//! and trust model.
//!
//! ## Quick start
//!
//! ```no_run
//! # let etf_bytes: Vec<u8> = vec![];
//! let analysis = erly_cprof::parse_bytes(&etf_bytes).unwrap();
//! println!("total calls: {}", analysis.total_call_count());
//! for module in analysis.modules() {
//!     println!("  {}: {}", module.module.as_str(), module.mod_call_count);
//! }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod parse;
mod probe;
mod types;

pub use error::CprofError;
pub use parse::bigint_to_u64;
pub use probe::probe;
pub use types::{CprofAnalysis, CprofFunction, CprofMfa, CprofModule};

/// Parse ETF-encoded bytes (with the 131 version prefix) of a
/// `cprof:analyse/0`, `cprof:analyse/1`, or `cprof:analyse/2`
/// return term.
///
/// Same as decoding the bytes into a [`erly_etf::Term`] and calling
/// [`parse_term`]. Pure; never panics on user input.
///
/// # Errors
///
/// - [`CprofError::Etf`] if the bytes are not valid ETF.
/// - [`CprofError::InvalidShape`] / [`CprofError::InvalidCount`] /
///   [`CprofError::InvalidMfa`] if the decoded term does not match the
///   cprof analyse return shape.
pub fn parse_bytes(bytes: &[u8]) -> Result<CprofAnalysis, CprofError> {
    let term = erly_etf::decode_with_prefix(bytes).map_err(CprofError::Etf)?;
    parse_term(term)
}

/// Parse a pre-decoded [`erly_etf::Term`] into a [`CprofAnalysis`].
///
/// Suitable for callers who already drove `erly-etf` themselves (e.g.
/// inside a salsa query graph that decodes once and feeds the term to
/// multiple consumers).
///
/// Accepts two top-level shapes:
/// - 2-tuple `{AllCallCount, ModList}` from `analyse/0` or
///   `analyse/1` when the argument is a limit integer.
/// - 3-tuple `{Mod, ModCallCount, FuncList}` from `analyse/1` when the
///   argument is a module atom, or from `analyse/2`. This is lifted to a
///   single-module [`CprofAnalysis`].
///
/// # Errors
///
/// - [`CprofError::InvalidShape`] if the top-level or nested structure
///   does not match the cprof analyse return shape.
/// - [`CprofError::InvalidCount`] if a count field is not a non-negative
///   integer.
/// - [`CprofError::InvalidMfa`] if an MFA tuple does not have the
///   expected `{atom, atom, non_neg_integer}` shape.
pub fn parse_term(term: erly_etf::Term) -> Result<CprofAnalysis, CprofError> {
    parse::parse_term(term)
}
