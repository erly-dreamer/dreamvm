//! Read-only decoder for `erlang:statistics(microstate_accounting)`
//! and `msacc:stats/0,2` outputs.
//!
//! Input is ETF bytes (as produced by `term_to_binary/1` of the
//! result term) or a pre-decoded [`rizer_etf::Term`]. Output is a
//! typed [`MsaccData`] containing one [`MsaccThread`] per thread the
//! runtime accounted for. Both `msacc_data` (raw microseconds) and
//! `msacc_stats` (percentages with per-thread system field) shapes
//! are accepted; the parser disambiguates on the `'$type'` map key
//! and rejects heterogeneous lists.
//!
//! See `docs/crates/rizer-msacc.md` for scope, format details, and
//! the trust model.
//!
//! ## Quick start
//!
//! ```no_run
//! let bytes = std::fs::read("msacc_data.etf").unwrap();
//! let data = rizer_msacc::parse_bytes(&bytes).unwrap();
//! for thread in data.threads() {
//!     println!("{:?}#{:?}: {} states", thread.thread_type, thread.id, thread.counters.len());
//! }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod parse;
mod probe;
mod types;

pub use error::MsaccError;
pub use probe::probe;
pub use types::{MsaccCounter, MsaccData, MsaccKind, MsaccState, MsaccThread, MsaccThreadType};

/// Parse ETF-encoded bytes (with the leading 131 version prefix)
/// of an msacc result term.
pub fn parse_bytes(bytes: &[u8]) -> Result<MsaccData, MsaccError> {
    let term = rizer_etf::decode_with_prefix(bytes)?;
    parse_term(term)
}

/// Parse a pre-decoded [`rizer_etf::Term`].
pub fn parse_term(term: rizer_etf::Term) -> Result<MsaccData, MsaccError> {
    parse::parse_term_inner(term)
}
