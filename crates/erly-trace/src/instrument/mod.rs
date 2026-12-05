//! Decode the structured terms returned by OTP's
//! `instrument:allocations/0,1` and `instrument:carriers/0,1` into
//! typed block-size histograms and per-carrier summaries.
//!
//! Input is ETF bytes (as produced by `term_to_binary/1` of the
//! result term) or a pre-decoded [`erly_etf::Term`]. Output is a
//! typed [`Allocations`] or [`Carriers`] value.
//!
//! ## Quick start
//!
//! ```
//! use erly_etf::{Term, encode_with_prefix};
//! use erly_symbols::Atom;
//!
//! // `{ok, {128, 0, #{}}}`: a minimal allocations result with no
//! // origins recorded. Real captures carry one entry per allocator
//! // origin; the parsed shape is the same.
//! let term = Term::Tuple(vec![
//!     Term::Atom(Atom::known("ok")),
//!     Term::Tuple(vec![
//!         Term::SmallInteger(128),
//!         Term::SmallInteger(0),
//!         Term::Map(Vec::new()),
//!     ]),
//! ]);
//! let bytes = encode_with_prefix(&term);
//! let allocs = erly_trace::instrument::parse_allocations_bytes(&bytes).unwrap();
//! assert_eq!(allocs.histogram_start(), 128);
//! assert!(allocs.origins().is_empty());
//! ```
//!
//! ## Background
//!
//! `instrument` is Erlang/OTP's allocator-introspection facility (in
//! `runtime_tools`). It scans the BEAM allocator state and returns
//! block-size histograms (`allocations`) and per-carrier summaries
//! (`carriers`). The result comes back as an in-process Erlang term
//! rather than a file: callers serialise it with `term_to_binary/1`
//! to inspect it later, archive it, or feed it to an off-VM
//! memory-pressure dashboard. This crate reads those bytes (or any
//! equivalent ETF-encoded term, or a pre-decoded [`erly_etf::Term`])
//! into typed values.
//!
//! If you are coming from Rust and have not used `instrument`: it is
//! the coarsest of the allocator introspection tools, answering "how
//! big are the memory blocks each allocator is handing out, and what
//! does each carrier look like?" A histogram groups allocated block
//! sizes into power-of-two buckets; a carrier is a contiguous memory
//! region an allocator owns. A carrier usually holds one allocator's
//! blocks, but when carrier pools are shared between allocator types
//! one carrier can hold several block types, so each
//! [`CarrierEntry`] lists its allocations per block type.
//!
//! ## Main entry points
//!
//! - [`parse_allocations_bytes`] / [`parse_allocations_term`] - decode
//!   an `instrument:allocations/0,1` result from ETF bytes or a
//!   pre-decoded [`erly_etf::Term`].
//! - [`parse_carriers_bytes`] / [`parse_carriers_term`] - decode an
//!   `instrument:carriers/0,1` result.
//! - [`Allocations`] - the typed allocations result: one
//!   [`OriginEntry`] per allocator origin, each carrying per-block-type
//!   [`TypeHistogram`]s.
//! - [`Carriers`] - the typed carriers result: one [`CarrierEntry`] per
//!   carrier, each with per-type [`CarrierAllocation`] aggregates and a
//!   free-block histogram.
//! - [`AllocationOrigin`] - the origin of an allocation set: a named
//!   atom, mfa, pid, or port.
//! - [`InstrumentError`] - typed errors. [`InstrumentError::NotEnabled`]
//!   is surfaced distinctly when `instrument:allocations` or
//!   `instrument:carriers` returned `{error, not_enabled}`:
//!   OTP's tag for a scan that gathered zero messages, either because
//!   the requested allocator types were not enabled or because the
//!   request selected no allocator/scheduler pair.
//!
//! ## Related crates
//!
//! - [`erly_etf`] - the external term format decoder these bytes come
//!   from. [`parse_allocations_term`] / [`parse_carriers_term`] take its
//!   [`erly_etf::Term`] directly.
//! - [`erly_symbols`] - the [`Atom`], [`Pid`], and [`Port`] identity types
//!   carried by the result, all re-exported here.
//! - `erly-inspect` - runtime clients (instrument blocking and
//!   tokio) that drive `instrument:allocations/1` and
//!   `instrument:carriers/1` over a dist connection and feed the reply
//!   through this parser.
//! - [`crate::msacc`], [`crate::cprof`], [`crate::eprof`],
//!   [`crate::fprof`] - sibling decoders for the other Erlang
//!   profilers' output formats.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io and pure: no sockets, no runtime, no threads, no logging.
//! The public surface is std-only plus `erly-etf`, `erly-symbols`, and
//! `thiserror`.
//!
//! Read-only: this crate decodes recorded `instrument` output.
//! Triggering and collecting a scan live is the job of the
//! `erly-inspect` instrument clients.
//!
//! The histogram bucket-boundary formulas described on
//! [`Allocations::histogram_start`] and [`Carriers::histogram_start`]
//! reflect OTP 27+ behavior. OTP 26 used a different slot formula and
//! would assign the same block sizes to different buckets.

mod error;
mod parse;
mod types;

pub use error::InstrumentError;
pub use types::{
    AllocationOrigin, Allocations, CarrierAllocation, CarrierEntry, Carriers, OriginEntry,
    TypeHistogram,
};

// Re-export the term and identity types carried by public fields,
// variants, and parameters (`AllocationOrigin::{Named, Mfa, Pid, Port}`,
// `TypeHistogram::block_type`, `InstrumentError::Etf`,
// `parse_*_term`) so callers need no direct `erly-etf` /
// `erly-symbols` dependency.
pub use erly_etf::{DecodeError, Term};
pub use erly_symbols::{Atom, Pid, Port};

/// Parse ETF-encoded bytes (with the leading 131 version prefix) of an
/// `instrument:allocations/0,1` result term.
///
/// Same as decoding the bytes into a [`erly_etf::Term`] and calling
/// [`parse_allocations_term`]. Pure; never panics on user input.
///
/// # Errors
///
/// - [`InstrumentError::Etf`] if the bytes are not valid ETF.
/// - [`InstrumentError::NotEnabled`] if `instrument:allocations`
///   returned `{error, not_enabled}`.
/// - [`InstrumentError::InvalidShape`] if the decoded term does not
///   match the allocations envelope or one of the inner shapes.
/// - [`InstrumentError::InvalidInteger`] if a numeric field is
///   malformed or out of range.
/// - [`InstrumentError::InvalidOrigin`] if an origin term is not an
///   atom, mfa, pid, or port.
pub fn parse_allocations_bytes(bytes: &[u8]) -> Result<Allocations, InstrumentError> {
    let term = erly_etf::decode_with_prefix(bytes)?;
    parse_allocations_term(term)
}

/// Parse a pre-decoded [`erly_etf::Term`] of an
/// `instrument:allocations/0,1` result.
///
/// Use this when you already decoded the bytes through `erly-etf` (for
/// example, to feed the same term to several decoders). For the common
/// case of parsing ETF bytes directly, [`parse_allocations_bytes`] is
/// shorter.
///
/// # Errors
///
/// - [`InstrumentError::NotEnabled`] if `instrument:allocations`
///   returned `{error, not_enabled}`.
/// - [`InstrumentError::InvalidShape`] if the term does not match the
///   allocations envelope or one of the inner shapes.
/// - [`InstrumentError::InvalidInteger`] if a numeric field is
///   malformed or out of range.
/// - [`InstrumentError::InvalidOrigin`] if an origin term is not an
///   atom, mfa, pid, or port.
pub fn parse_allocations_term(term: erly_etf::Term) -> Result<Allocations, InstrumentError> {
    parse::parse_allocations_inner(term)
}

/// Parse ETF-encoded bytes of an `instrument:carriers/0,1` result.
///
/// Same as decoding the bytes into a [`erly_etf::Term`] and calling
/// [`parse_carriers_term`]. Pure; never panics on user input.
///
/// # Errors
///
/// - [`InstrumentError::Etf`] if the bytes are not valid ETF.
/// - [`InstrumentError::NotEnabled`] if `instrument:carriers`
///   returned `{error, not_enabled}`.
/// - [`InstrumentError::InvalidShape`] if the decoded term does not
///   match the carriers envelope or one of the inner shapes.
/// - [`InstrumentError::InvalidInteger`] if a numeric field is
///   malformed or out of range.
pub fn parse_carriers_bytes(bytes: &[u8]) -> Result<Carriers, InstrumentError> {
    let term = erly_etf::decode_with_prefix(bytes)?;
    parse_carriers_term(term)
}

/// Parse a pre-decoded [`erly_etf::Term`] of an
/// `instrument:carriers/0,1` result.
///
/// Use this when you already decoded the bytes through `erly-etf` (for
/// example, to feed the same term to several decoders). For the common
/// case of parsing ETF bytes directly, [`parse_carriers_bytes`] is
/// shorter.
///
/// # Errors
///
/// - [`InstrumentError::NotEnabled`] if `instrument:carriers`
///   returned `{error, not_enabled}`.
/// - [`InstrumentError::InvalidShape`] if the term does not match the
///   carriers envelope or one of the inner shapes.
/// - [`InstrumentError::InvalidInteger`] if a numeric field is
///   malformed or out of range.
pub fn parse_carriers_term(term: erly_etf::Term) -> Result<Carriers, InstrumentError> {
    parse::parse_carriers_inner(term)
}
