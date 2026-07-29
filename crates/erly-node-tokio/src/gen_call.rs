//! gen:call envelope re-exports.
//!
//! The canonical `GenCallEnvelope` / `GenCallTag` live in
//! `erly-node-substrate`; this module re-exports them and keeps the
//! `decode_gen_call` convenience wrapper that existing callers import.

use erly_etf::Term;

pub use erly_node_substrate::{GenCallEnvelope, GenCallTag};

/// Try to decode a term as a `'$gen_call'` message.
///
/// Thin wrapper over [`GenCallEnvelope::try_from_term`].
pub fn decode_gen_call(term: &Term) -> Option<GenCallEnvelope> {
    GenCallEnvelope::try_from_term(term)
}
