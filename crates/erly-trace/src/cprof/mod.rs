//! Decode the structured term that OTP's `cprof:analyse/0,1,2` returns
//! into typed per-module and per-function call-count data.
//!
//! `cprof` is Erlang/OTP's call-count profiler. It counts how many
//! times each function is called while the counters are active, without
//! the timing overhead of `fprof` or `eprof`. The result comes back as
//! an in-process Erlang term rather than a file: callers serialise it
//! with `term_to_binary/1` to inspect it later or off-VM. This crate
//! reads those bytes (or a pre-decoded [`erly_etf::Term`]) into a typed
//! [`CprofAnalysis`].
//!
//! ## Quick start
//!
//! ```
//! // ETF bytes for `{0, []}`: a `cprof:analyse(0)` result with zero
//! // total calls and an empty module list. Real recordings carry one
//! // entry per module and per function; the shape is the same.
//! let bytes: &[u8] = &[
//!     131,            // ETF version magic
//!     104, 2,         // SMALL_TUPLE_EXT, arity 2
//!     97, 0,          // SMALL_INTEGER_EXT: AllCallCount = 0
//!     106,            // NIL_EXT: empty module list
//! ];
//! let analysis = erly_trace::cprof::parse_bytes(bytes).unwrap();
//! assert_eq!(analysis.total_call_count(), 0);
//! assert!(analysis.modules().is_empty());
//! ```
//!
//! ## Background
//!
//! If you are coming from Rust and have not used cprof: it is the
//! lightest of Erlang's three built-in profilers. `eprof` produces a
//! text report, `fprof` writes a binary trace file, and `cprof` only
//! bumps per-function counters without generating trace messages.
//! Lightweight is relative, not free: OTP's own docs measure roughly
//! ten percent degradation on their workload (cprof.erl), so the
//! overhead is real but small and workload-dependent. The trade-off
//! is that cprof gives call counts and nothing else: no timing, no
//! call graph, no allocations. The return term of
//! `cprof:analyse/0` has the shape
//! `{AllCallCount, [{Module, ModCallCount, [{{Module, Function, Arity}, FuncCallCount}, ...]}, ...]}`,
//! sorted by descending call count. [`parse_bytes`] and [`parse_term`]
//! accept the aggregate 2-tuple shape (from `analyse/0` and
//! `analyse(Limit)`) and the single-module 3-tuple shape (from
//! `analyse(Module)` and `analyse(Module, Limit)`), lifting the latter
//! to a one-element [`CprofAnalysis`].
//!
//! ## Main entry points
//!
//! - [`parse_bytes`] - decode ETF bytes (with the leading 131 version
//!   byte) of a `cprof:analyse` return term.
//! - [`parse_term`] - decode a pre-decoded [`erly_etf::Term`], for
//!   callers that already drove `erly-etf` themselves.
//! - [`probe`] - cheap byte-level check for whether a slice looks like
//!   cprof output. Useful when routing bytes between several erly
//!   format decoders.
//! - [`CprofAnalysis`] - the typed result: total call count plus one
//!   [`CprofModule`] per analysed module.
//! - [`CprofError`] - typed errors for each failure mode (bad ETF, wrong
//!   shape, malformed count, malformed MFA).
//!
//! ## Related crates
//!
//! - [`erly_etf`] - the external term format decoder these bytes come
//!   from. [`parse_term`] takes its [`erly_etf::Term`] directly.
//! - [`erly_symbols`] - the [`Atom`] and [`Mfa`] identity types embedded in
//!   the parsed result, both re-exported here.
//! - `erly-inspect` - runtime clients (cprof blocking and tokio)
//!   that drive `cprof:start/*`, `stop/0`, `restart/0`, and
//!   `analyse/*` over a dist connection and feed the reply through
//!   this parser.
//! - [`crate::eprof`], [`crate::fprof`] - sibling decoders for the
//!   other two Erlang profilers' output formats.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io and pure: no sockets, no runtime, no threads, no logging.
//! The public surface is std-only plus `erly-etf`, `erly-symbols`, and
//! `thiserror`.
//!
//! The `serde` feature (off by default) adds `Serialize` and
//! `Deserialize` derives on the public types; [`CprofError`] is not
//! serde-derived, since errors are returned at the call site rather
//! than persisted.
//!
//! Read-only: this crate decodes recorded cprof output. Starting,
//! stopping, and driving cprof live is the job of the runtime clients
//! in `erly-inspect`.

mod error;
mod parse;
mod probe;
mod types;

pub use error::CprofError;
pub use probe::probe;
pub use types::{CprofAnalysis, CprofFunction, CprofModule};

// Re-export the term and identity types that appear in public field,
// variant, and parameter positions (`CprofModule::module`,
// `CprofFunction::mfa`, `CprofError::Etf`, `parse_term`) so callers do
// not need direct deps on `erly-etf` / `erly-symbols`.
pub use erly_etf::{DecodeError, Term};
pub use erly_symbols::{Atom, Mfa};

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
/// Use this when you already decoded the bytes through `erly-etf` (for
/// example, to feed the same term to several decoders). For the common
/// case of parsing ETF bytes directly, [`parse_bytes`] is shorter.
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
