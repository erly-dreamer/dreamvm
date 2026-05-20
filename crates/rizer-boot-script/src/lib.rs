//! Typed view over OTP `.boot` file term shapes.
//!
//! A `.boot` file contains one ETF-encoded Erlang term:
//! `{script, {Name, Vsn}, Instructions}`. This crate accepts that term
//! (as a [`rizer_etf::Term`] or raw bytes), validates its structure, and
//! returns a typed [`BootScript`] value with each load-time instruction
//! modelled as a variant of the [`Instruction`] enum.
//!
//! # Entry points
//!
//! - [`parse_bytes`]: parse raw `.boot` bytes into a [`BootScript`].
//! - [`from_term`]: parse a pre-decoded `rizer_etf::Term`.
//! - [`encode_bytes`]: encode a [`BootScript`] back to `.boot` bytes.
//! - [`to_term`]: encode a [`BootScript`] to a `rizer_etf::Term`.
//!
//! # Design notes
//!
//! Two input paths: callers with raw `.boot` bytes use [`parse_bytes`];
//! callers who already hold a decoded `Term` (e.g. from a release tarball
//! walked by `rizer-release`) use [`from_term`]. Both produce the same
//! [`BootScript`] for the same logical file.
//!
//! Two output paths for symmetric round-trip: [`to_term`] produces the
//! `{script, {Name, Vsn}, Instructions}` `Term`; [`encode_bytes`] wraps
//! it with the ETF version prefix. `parse_bytes(encode_bytes(s)) == Ok(s)`
//! for any well-formed [`BootScript`]; structural round-trip is the
//! invariant, not byte-level identity (ETF allows multiple encodings of
//! the same logical term).
//!
//! The instruction set is closed: `init.erl::eval_script/2` accepts
//! exactly the seven tags modelled by [`Instruction`]. Unknown tags surface
//! as [`BootScriptError::UnknownInstruction`] rather than being passed
//! through opaquely.
//!
//! Layer 2 per ADR 0001 (depends on `rizer-symbols`, `rizer-etf`).
//! Sans-io per ADR 0002. No `unsafe`.
//!
//! See `docs/crates/rizer-boot-script.md` for the full scope, performance
//! budget, test strategy, and open questions.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub(crate) mod decoding;
pub(crate) mod encoding;
pub mod error;
mod probe;
mod types;

pub use error::{BootScriptError, TermDescription};
pub use probe::probe;
pub use types::{ApplyMfa, BootScript, Instruction};

/// Parse raw `.boot` bytes into a typed [`BootScript`].
///
/// The bytes must be a complete ETF-encoded term with the leading `131`
/// version byte, as written by
/// `systools_make:generate_script/4` via `file:write_file(_, term_to_binary(Script))`.
///
/// ETF decode failures surface as [`BootScriptError::DecodeBytes`];
/// structural errors (wrong top-level shape, unknown instruction tag, etc.)
/// surface as the other variants.
pub fn parse_bytes(bytes: &[u8]) -> Result<BootScript, BootScriptError> {
    decoding::parse_bytes(bytes)
}

/// Parse a `rizer_etf::Term` into a typed [`BootScript`].
///
/// The input must be the top-level term from a `.boot` file:
/// `{script, {Name, Vsn}, Instructions}` as produced by
/// `systools_make:generate_script/4`.
///
/// Use this entry point when the term has already been decoded (e.g.
/// extracted from a release tarball by `rizer-release`).
pub fn from_term(term: rizer_etf::Term) -> Result<BootScript, BootScriptError> {
    decoding::from_term(term)
}

/// Encode a [`BootScript`] as raw `.boot` bytes.
///
/// Equivalent to `rizer_etf::encode_with_prefix(&to_term(script))`.
/// The produced bytes are valid input to [`parse_bytes`].
///
/// Byte-level identity with OTP-generated `.boot` files is not guaranteed;
/// structural round-trip (`parse_bytes(encode_bytes(s)) == Ok(s)`) is.
pub fn encode_bytes(script: &BootScript) -> Vec<u8> {
    encoding::encode_bytes(script)
}

/// Encode a [`BootScript`] as a `rizer_etf::Term`.
///
/// Produces the canonical `{script, {Name, Vsn}, Instructions}` 3-tuple.
/// The result is valid input to [`from_term`].
pub fn to_term(script: &BootScript) -> rizer_etf::Term {
    encoding::to_term(script)
}
