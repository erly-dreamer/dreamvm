//! Read and write OTP `.boot` files.
//!
//! A `.boot` file is the load-time program OTP's `systools` emits for a
//! release and the BEAM emulator's `init` interprets at startup. This
//! crate parses it into a typed [`BootScript`] with each instruction
//! modelled as a variant of [`Instruction`], and writes a [`BootScript`]
//! back out to `.boot` bytes.
//!
//! ## Quick start
//!
//! ```
//! use erly_release::boot_script::{
//!     ApplyMfa, BootScript, Instruction, encode_bytes, parse_bytes,
//! };
//! use erly_etf::Term;
//! use erly_symbols::Atom;
//!
//! let script = BootScript {
//!     name: "myapp".to_string(),
//!     vsn: "0.1.0".to_string(),
//!     instructions: vec![
//!         Instruction::PrimLoad(vec![Atom::known("kernel")]),
//!         Instruction::Apply(ApplyMfa {
//!             module: Atom::known("application"),
//!             function: Atom::known("start_boot"),
//!             args: vec![Term::Atom(Atom::known("myapp"))],
//!         }),
//!     ],
//! };
//!
//! let bytes = encode_bytes(&script);
//! let reparsed = parse_bytes(&bytes).unwrap();
//! assert_eq!(reparsed, script);
//! ```
//!
//! ## Background
//!
//! A `.boot` file is one ETF-encoded term: the 3-tuple
//! `{script, {Name, Vsn}, Instructions}`. `systools_make:generate_script/4`
//! writes it via `term_to_binary/1`; `init.erl::eval_script/2` walks the
//! instruction list at boot time. Each instruction is a tagged tuple
//! (`{primLoad, ...}`, `{apply, ...}`, ...) that drives a load-time action.
//!
//! If you are coming from Rust: ETF is Erlang's binary term format, the
//! role serde plus a binary encoder would play in a Rust-only project, but
//! the value types are Erlang-specific. This crate sits on top of
//! [`erly_etf`] and projects the decoded [`erly_etf::Term`] into a typed
//! view, so you never handle raw wire shapes. The instruction set is
//! small and closed, mirroring exactly the tags `init.erl::eval_script/2`
//! accepts.
//!
//! ## Main entry points
//!
//! - [`parse_bytes`] / [`encode_bytes`]: read and write raw `.boot`
//!   bytes (an ETF term with the leading `131` version byte).
//! - [`from_term`] / [`to_term`]: read and write a pre-decoded
//!   [`erly_etf::Term`], for callers who already hold one (for example
//!   extracted from a release tarball).
//! - [`BootScript`]: the typed view, holding the name, version, and a
//!   `Vec` of [`Instruction`]s in source order.
//! - [`probe`]: cheap byte-level check for whether a slice is a `.boot`
//!   file, before paying for a full decode.
//! - [`BootScript::resolve_paths`] / [`resolve_path`]: expand `$ROOT` and
//!   `$Var` placeholders in `path` instructions; the caller supplies the
//!   bindings.
//! - [`BootScriptError`]: typed errors for each failure mode.
//!
//! ## Related crates
//!
//! - [`erly_etf`]: the external term format codec this crate is built on.
//!   Byte-level decode and encode happen there.
//! - [`erly_symbols`]: the [`erly_symbols::Atom`] identity type carried by
//!   module names and tags.
//! - `erly-release`'s sibling modules (`relup`, `appup`, the tarball
//!   walker): the other release artifacts this crate parses. OTP's
//!   `systools` *generates* boot scripts from release specs; this module
//!   *reads* them.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: no sockets, no runtime, no threads, no logging. [`BootScript`]
//! is `Send + Sync + 'static` and made of owned values (no borrows into
//! the source [`erly_etf::Term`]). No `unsafe`.
//!
//! The crate reads the *shape* of a boot script. It does not execute the
//! script (call `apply`, load modules, or start kernel processes), and it
//! does not validate that referenced modules or MFAs exist on disk.
//! `parse_bytes(encode_bytes(s)) == Ok(s)` holds for any well-formed
//! [`BootScript`]; byte-level identity with OTP-generated files is not
//! guaranteed because ETF allows multiple encodings of the same logical
//! term.

pub(crate) mod decoding;
pub(crate) mod encoding;
pub mod error;
mod probe;
pub mod resolve;
mod types;

pub use error::{BootScriptError, TermDescription};

// The term vocabulary this crate parses over and hands back:
// `from_term` takes a `Term` and `Instruction::Progress` carries one,
// `BootScriptError::DecodeBytes` carries the ETF `DecodeError`, and
// `BootScriptError::UnknownInstruction.tag` is an `Atom`.
pub use erly_etf::{DecodeError, Term};
pub use erly_symbols::Atom;
pub use probe::probe;
pub use resolve::{ResolveError, resolve_path};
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

/// Parse an `erly_etf::Term` into a typed [`BootScript`].
///
/// The input must be the top-level term from a `.boot` file:
/// `{script, {Name, Vsn}, Instructions}` as produced by
/// `systools_make:generate_script/4`.
///
/// Use this entry point when the term has already been decoded (e.g.
/// extracted from a release tarball by `erly-release`).
pub fn from_term(term: erly_etf::Term) -> Result<BootScript, BootScriptError> {
    decoding::from_term(term)
}

/// Encode a [`BootScript`] as raw `.boot` bytes.
///
/// Equivalent to `erly_etf::encode_with_prefix(&to_term(script))`.
/// The produced bytes are valid input to [`parse_bytes`].
///
/// Byte-level identity with OTP-generated `.boot` files is not guaranteed;
/// structural round-trip (`parse_bytes(encode_bytes(s)) == Ok(s)`) is,
/// for terms that survive ETF encoding canonically. Runtime-constructed
/// degenerate shapes normalize: an empty proper list encodes as the nil
/// tag and re-parses as `Term::Nil`, and ETF carries no zero-byte
/// bit-binary form (OTP has rejected `BIT_BINARY_EXT` with no data since
/// 29.0.5), so an empty `Term::BitBinary` encodes as a plain binary and
/// re-parses as `Term::Binary` with the same byte content.
pub fn encode_bytes(script: &BootScript) -> Vec<u8> {
    encoding::encode_bytes(script)
}

/// Encode a [`BootScript`] as an `erly_etf::Term`.
///
/// Produces the canonical `{script, {Name, Vsn}, Instructions}` 3-tuple.
/// The result is valid input to [`from_term`].
pub fn to_term(script: &BootScript) -> erly_etf::Term {
    encoding::to_term(script)
}
