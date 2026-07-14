//! `'$gen_call'` envelope handling.
//!
//! The `GenCallEnvelope` and `GenCallTag` value types (and their
//! `try_from_term` decoder) live in `erly-node-substrate`, the canonical home
//! shared by the `NodeSubstrate` trait and every implementor. They are
//! re-exported here so consumer import paths (`erly_node_blocking::GenCallEnvelope`,
//! `erly_node_blocking::GenCallTag`) keep working.
//!
//! The `alias` atom helper stays here as a node implementation detail. The
//! system-message tag decoder (`decode_gen_call_tag_pub`) lives in
//! `erly-node-substrate` (as `try_decode_system_message` /
//! `classify_system_message`) so both node siblings share one copy.

use erly_symbols::Atom;

pub use erly_node_substrate::{GenCallEnvelope, GenCallTag};

// The `alias` atom for building the alias term without re-constructing
// it at each call site.
pub(crate) fn alias_atom() -> Atom {
    Atom::known("alias")
}

// Tag-decoding tests now live in erly-node-substrate's value_types.rs
// (the canonical home); envelope round-trip tests are in the same place.
