//! Read-only decoder for `instrument:allocations/0,1` and
//! `instrument:carriers/0,1` outputs.
//!
//! Input is ETF bytes (as produced by `term_to_binary/1` of the
//! result term) or a pre-decoded [`rizer_etf::Term`]. Output is a
//! typed [`Allocations`] or [`Carriers`] value containing per-origin
//! block-size histograms or per-carrier summaries.
//!
//! Both BIFs return `{ok, ...} | {error, not_enabled}`; the
//! parsers surface the not-enabled case as
//! [`InstrumentError::NotEnabled`] rather than a generic shape
//! error since it is operationally expected (the caller enables
//! the requested allocator types and retries).
//!
//! See `docs/crates/rizer-instrument.md` for scope, format details,
//! and the trust model.
//!
//! ## Quick start
//!
//! ```no_run
//! let bytes = std::fs::read("allocations.etf").unwrap();
//! let allocs = rizer_instrument::parse_allocations_bytes(&bytes).unwrap();
//! for origin in allocs.origins() {
//!     println!("{:?}: {} block types", origin.origin, origin.types.len());
//! }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod parse;
mod types;

pub use error::InstrumentError;
pub use types::{
    AllocationOrigin, Allocations, CarrierAllocation, CarrierEntry, Carriers, OriginEntry,
    TypeHistogram,
};

/// Parse ETF-encoded bytes (with the leading 131 version prefix)
/// of an `instrument:allocations/0,1` result term.
pub fn parse_allocations_bytes(bytes: &[u8]) -> Result<Allocations, InstrumentError> {
    let term = rizer_etf::decode_with_prefix(bytes)?;
    parse_allocations_term(term)
}

/// Parse a pre-decoded [`rizer_etf::Term`] of an
/// `instrument:allocations/0,1` result.
pub fn parse_allocations_term(term: rizer_etf::Term) -> Result<Allocations, InstrumentError> {
    parse::parse_allocations_inner(term)
}

/// Parse ETF-encoded bytes of an `instrument:carriers/0,1`
/// result.
pub fn parse_carriers_bytes(bytes: &[u8]) -> Result<Carriers, InstrumentError> {
    let term = rizer_etf::decode_with_prefix(bytes)?;
    parse_carriers_term(term)
}

/// Parse a pre-decoded [`rizer_etf::Term`] of an
/// `instrument:carriers/0,1` result.
pub fn parse_carriers_term(term: rizer_etf::Term) -> Result<Carriers, InstrumentError> {
    parse::parse_carriers_inner(term)
}
