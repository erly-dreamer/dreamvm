//! gen:call envelope re-exports.
//!
//! The canonical `GenCallEnvelope` / `GenCallTag` live in
//! `erly-node-substrate`; this module re-exports them and keeps the
//! node-internal `alias_atom` helper plus the `decode_gen_call` convenience
//! wrapper that existing consumers import.

use erly_etf::Term;
use erly_symbols::Atom;

pub use erly_node_substrate::{GenCallEnvelope, GenCallTag};

/// The atom used in the alias path reply: `'alias'`.
pub(crate) fn alias_atom() -> Atom {
    Atom::from_utf8(b"alias").expect("'alias' is valid UTF-8")
}

/// Try to decode a term as a `'$gen_call'` message.
///
/// Thin wrapper over [`GenCallEnvelope::try_from_term`].
pub fn decode_gen_call(term: &Term) -> Option<GenCallEnvelope> {
    GenCallEnvelope::try_from_term(term)
}
