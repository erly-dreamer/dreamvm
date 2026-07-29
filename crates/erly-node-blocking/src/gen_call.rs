//! `'$gen_call'` envelope handling.
//!
//! The `GenCallEnvelope` and `GenCallTag` value types (and their
//! `try_from_term` decoder) live in `erly-node-substrate`, the canonical home
//! shared by the `NodeSubstrate` trait and every implementor. They are
//! re-exported here so caller import paths (`erly_node_blocking::GenCallEnvelope`,
//! `erly_node_blocking::GenCallTag`) keep working.
//!
//! The system-message tag decoder lives in `erly-node-substrate` (as
//! `try_decode_system_message` /
//! `classify_system_message`) so both node siblings share one copy.

pub use erly_node_substrate::{GenCallEnvelope, GenCallTag};

// Tag-decoding tests now live in erly-node-substrate's value_types.rs
// (the canonical home); envelope round-trip tests are in the same place.
