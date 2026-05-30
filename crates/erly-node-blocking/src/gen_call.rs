//! `'$gen_call'` envelope handling.
//!
//! The `GenCallEnvelope` and `GenCallTag` value types (and their
//! `try_from_term` decoder) were lifted into `erly-node-substrate` (ADR 0034,
//! Open Question 1) so a single canonical definition serves the
//! `NodeSubstrate` trait and every implementor. They are re-exported here so
//! existing consumer import paths (`erly_node_blocking::GenCallEnvelope`,
//! `erly_node_blocking::GenCallTag`) keep working unchanged.
//!
//! The `alias` atom helper stays here as a node implementation detail. The
//! system-message tag decoder (`decode_gen_call_tag_pub`) has moved to
//! `erly-node-substrate` (as `try_decode_system_message` / `classify_system_message`)
//! so both node siblings share one copy.

use erly_symbols::Atom;

pub use erly_node_substrate::{GenCallEnvelope, GenCallTag};

// Expose the `known_atom` helper we need for building the alias term without
// allocating a new Atom each time.
pub(crate) fn alias_atom() -> Atom {
    Atom::from_utf8(b"alias").expect("alias is valid UTF-8")
}

// Tag-decoding tests now live in erly-node-substrate's value_types.rs
// (the canonical home); envelope round-trip tests are in the same place.
