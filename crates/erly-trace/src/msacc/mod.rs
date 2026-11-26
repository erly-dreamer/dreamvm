//! Decode the structured terms returned by `msacc:stats/0` and
//! `msacc:stats/2` (the normalized microstate accounting views) into
//! typed per-thread microstate accounting data.
//!
//! `msacc` is Erlang/OTP's microstate profiler. It counts the time each
//! scheduler, async, dirty-CPU, dirty-I/O, poll, and aux thread spends
//! in named states (`alloc`, `gc`, `sleep`, `port`, `send`, ...). The
//! result comes back as an in-process Erlang term rather than a file:
//! callers serialise it with `term_to_binary/1` to inspect it later,
//! archive it, or feed it to an off-VM dashboard. This crate reads
//! those bytes (or a pre-decoded [`erly_etf::Term`]) into a typed
//! [`MsaccData`].
//!
//! The parser requires the normalized shape: every thread map carries a
//! `'$type'` marker (`msacc_data` or `msacc_stats`) and microsecond or
//! percentage counters, both of which `msacc:stats/0,2` adds over the
//! raw `erlang:statistics(microstate_accounting)` result (whose thread
//! maps have only `counters`, `id`, and `type` keys, with counters in
//! native perf-counter units per `erts_msacc_gather_stats` in
//! `erts/emulator/beam/erl_msacc.c`). Raw BIF output does not decode
//! here; wrap it with `msacc:stats/0` first.
//!
//! ## Quick start
//!
//! ```
//! // ETF bytes for `[]`: an msacc capture with no threads. Real
//! // captures carry one entry per scheduler, async, dirty, poll, and
//! // aux thread; the parsed shape is the same.
//! let bytes: &[u8] = &[
//!     131,            // ETF version magic
//!     106,            // NIL_EXT: empty thread list
//! ];
//! let data = erly_trace::msacc::parse_bytes(bytes).unwrap();
//! assert!(data.threads().is_empty());
//! assert_eq!(data.kind(), erly_trace::msacc::MsaccKind::Data);
//! ```
//!
//! ## Background
//!
//! If you are coming from Rust and have not used msacc: it is the
//! finest-grained of Erlang's built-in profilers. Where `eprof` and
//! `fprof` attribute time to function calls, msacc attributes time to
//! *runtime states* on a per-thread basis. A scheduler thread might
//! spend 12 ms in `emulator` (running BEAM instructions), 4 ms in `gc`
//! (garbage collecting), and 1 ms in `sleep` (idle). Aggregating across
//! threads gives a system-wide view of where the runtime spends its
//! wall-clock time.
//!
//! msacc ships two result shapes. The **data** form (`msacc:stats/0`)
//! carries microseconds per state. The **stats** form
//! (`msacc:stats(realtime, _)` or `msacc:stats(runtime, _)`) carries
//! per-state percentages plus a per-thread system percentage. The
//! parser disambiguates on the `$type` map key and rejects lists that
//! mix the two.
//!
//! ## Main entry points
//!
//! - [`parse_bytes`] - decode ETF bytes (with the leading 131 version
//!   byte) of an msacc result term.
//! - [`parse_term`] - decode a pre-decoded [`erly_etf::Term`], for
//!   callers that already drove `erly-etf` themselves.
//! - [`probe`] - cheap byte-level check for whether a slice looks like
//!   msacc output. Useful when routing bytes between several erly
//!   format decoders.
//! - [`MsaccData`] - the typed result: one [`MsaccThread`] entry
//!   per source row (per-thread or a merged type group, following
//!   the producing selector and its input).
//! - [`MsaccState`] - the fifteen-state OTP catalogue (`alloc`, `gc`,
//!   `sleep`, `port`, ...).
//! - [`MsaccCounter`] - the counter cell, shaped by [`MsaccKind`].
//! - [`MsaccError`] - typed errors for each failure mode (bad ETF,
//!   wrong shape, malformed integer or float).
//!
//! ## Related crates
//!
//! - [`erly_etf`] - the external term format decoder these bytes come
//!   from. [`parse_term`] takes its [`erly_etf::Term`] directly.
//! - [`erly_symbols`] - the [`Atom`](erly_symbols::Atom) identity type
//!   used for state and thread-type categorisation.
//! - `erly-inspect` - runtime clients (`msacc` blocking and tokio)
//!   that drive `msacc:available/0`, `msacc:start/1`, and
//!   `msacc:stats/0` over a dist connection and feed the reply
//!   through this parser.
//! - [`crate::eprof`], [`crate::fprof`], [`crate::cprof`] - sibling
//!   decoders for the other Erlang profilers' output formats.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io and pure: no sockets, no runtime, no threads, no logging.
//! The public surface is std-only plus `erly-etf`, `erly-symbols`, and
//! `thiserror`.
//!
//! The `serde` feature (off by default) adds `Serialize` and
//! `Deserialize` derives on the public types; [`MsaccError`] is not
//! serde-derived, since errors are returned at the call site rather
//! than persisted.
//!
//! Read-only: this crate decodes recorded msacc output. Starting,
//! stopping, and sampling msacc live is the job of the sibling client
//! crates.

mod error;
mod parse;
mod probe;
mod types;

pub use error::MsaccError;
pub use probe::probe;
pub use types::{MsaccCounter, MsaccData, MsaccKind, MsaccState, MsaccThread, MsaccThreadType};

// Re-export the term types carried by public parameters and error
// variants (`parse_term`, `MsaccError::Etf`) so callers need no direct
// `erly-etf` dependency.
pub use erly_etf::{DecodeError, Term};

/// Parse ETF-encoded bytes (with the leading 131 version prefix) of an
/// msacc result term.
///
/// Same as decoding the bytes into a [`erly_etf::Term`] and calling
/// [`parse_term`]. Pure; never panics on user input.
///
/// # Errors
///
/// - [`MsaccError::Etf`] if the bytes are not valid ETF.
/// - [`MsaccError::InvalidShape`] if the decoded term does not match
///   the msacc thread-list shape.
/// - [`MsaccError::InvalidInteger`] / [`MsaccError::InvalidFloat`] if a
///   numeric field is malformed.
pub fn parse_bytes(bytes: &[u8]) -> Result<MsaccData, MsaccError> {
    let term = erly_etf::decode_with_prefix(bytes)?;
    parse_term(term)
}

/// Parse a pre-decoded [`erly_etf::Term`] into an [`MsaccData`].
///
/// Use this when you already decoded the bytes through `erly-etf` (for
/// example, to feed the same term to several decoders). For the common
/// case of parsing ETF bytes directly, [`parse_bytes`] is shorter.
///
/// Accepts both the `msacc_data` form (microseconds, from
/// `msacc:stats/0`) and the `msacc_stats` form (percentages, from
/// `msacc:stats/2`), and rejects lists that mix the two.
///
/// # Errors
///
/// - [`MsaccError::InvalidShape`] if the top-level or nested structure
///   does not match the msacc shape, or if the list mixes `msacc_data`
///   and `msacc_stats` threads.
/// - [`MsaccError::InvalidInteger`] / [`MsaccError::InvalidFloat`] if a
///   numeric field is malformed.
pub fn parse_term(term: erly_etf::Term) -> Result<MsaccData, MsaccError> {
    parse::parse_term_inner(term)
}
