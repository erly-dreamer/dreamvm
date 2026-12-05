//! Parse the `ei_format` text-term dialect that OTP's `erl_call`
//! command-line tool reads from its `-a 'Module Function Args'`
//! argument, producing a typed [`Term`] value plus the count of
//! trailing bytes the scanner did not consume. For the accepted
//! surface the result is the term `erl_call` would build and ship to
//! the remote node, with one documented normalization: for the
//! eager-`|` improper-list family, where `ei` emits bytes no single
//! ETF term reproduces, this scanner returns the semantically-correct
//! improper-list `Term` instead.
//!
//! ## Quick start
//!
//! ```
//! use erly_etf::ei::ei_term::{parse_term, parse_term_only, Term};
//!
//! // `erl_call -a 'lists seq [1,5]'` parses its Args list as one term.
//! let term = parse_term_only(b"[1,5]").unwrap();
//! assert_eq!(term, Term::List {
//!     elements: vec![Term::SmallInteger(1), Term::SmallInteger(5)],
//!     tail: Box::new(Term::Nil),
//! });
//!
//! // The dialect parses one term and reports trailing bytes it ignored.
//! let parsed = parse_term(b"[1,2]XYZ").unwrap();
//! assert_eq!(parsed.consumed, 5);
//! assert_eq!(parsed.trailing, 3);
//! ```
//!
//! ## Background
//!
//! `erl_call` is OTP's CLI for invoking a function on a running BEAM
//! node over RPC. Its `-a 'Module Function Args'` flag takes a term as
//! text; OTP parses `Args` with the `ei` C library's
//! `ei_x_format_wo_ver` function. That scanner has its own grammar,
//! separate from standard Erlang term syntax and from what
//! `file:consult/1` accepts: it rejects `<<binaries>>`, does not
//! process backslash escapes, truncates over-long bare atoms instead
//! of failing, and stops after the first term (ignoring trailing
//! bytes). This crate reproduces that grammar, so except for the
//! eager-`|` normalization documented above, the [`Term`] you get
//! matches what `erl_call` would have shipped.
//!
//! If you are parsing a `.app`, `.rel`, or `.appup` file instead, use
//! `crate::consult` (the `consult` feature): the `file:consult/1` dialect
//! it parses is richer and the two grammars diverge in both directions.
//!
//! ## Main entry points
//!
//! - [`parse_term`] - parse a single term from the front of a byte
//!   slice, returning the [`Term`] plus how many bytes the scanner
//!   consumed and how many are trailing.
//! - [`parse_term_only`] - convenience that returns just the [`Term`].
//! - [`probe`] - cheap byte-level check for whether the input looks
//!   like an `ei_format` term. A weak probe; run it last, after all
//!   binary-format probes.
//! - [`Parsed`] - the result struct returned by [`parse_term`].
//! - [`ParseError`] / [`ParseErrorKind`] - typed errors carrying the
//!   byte offset and the structural origin of a rejection.
//!
//! ## Related crates
//!
//! - [`crate`] - provides the [`Term`] value type this module
//!   returns. Re-exported here so callers need not depend on
//!   `erly-etf` directly.
//! - [`erly_symbols`] - provides the [`Atom`](erly_symbols::Atom)
//!   carried by `Term::Atom`.
//! - `crate::consult` (the `consult` feature) - parses the standard
//!   `file:consult/1` Erlang term syntax. A different grammar; use it
//!   for `.app`, `.rel`, and `.appup` files.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: no sockets, no runtime, no threads, no logging. Parsing is
//! linear in the input length: a forward scan whose numeric path
//! re-reads its scanned prefix the way C `strtod` does, so a byte can
//! be visited more than once.
//!
//! The accepted surface matches OTP's `ei_format` scanner: bare and
//! single-quoted atoms, integers, floats (with C `strtod` exponent
//! handling), double-quoted strings (charlist shape), tuples, lists,
//! and `#{...}` maps. The input is bytes, not UTF-8 text: atom bytes
//! decode as latin-1 (matching `ei`'s `ERLANG_LATIN1` path), and the
//! bytes of a `"..."` string become a charlist of byte-valued
//! integers. The following are rejected or absent, matching `ei`:
//!
//! - **Binaries.** No `<<...>>` literal syntax; a leading `<` is
//!   rejected with [`ParseErrorKind::UnexpectedByte`].
//! - **Escape sequences.** `\n`, `\t`, and similar backslash escapes
//!   are not processed; the backslash stays a literal byte inside
//!   strings and quoted atoms.
//! - **Vararg directives.** A `~` in a term position (the `~a`, `~s`,
//!   ... directive path) is rejected; a `~` in literal text, for
//!   example inside `"..."`, is preserved. `erl_call` passes no
//!   varargs, so the directives are unusable there, and the
//!   `erl_call` port in `dreamvm-runner` additionally rejects any `~`
//!   in the whole argument before scanning.
//! - **Multi-term parsing.** The dialect parses one term and stops;
//!   trailing bytes are reported via [`Parsed::trailing`], not
//!   consumed.
//!
//! Nesting depth is not limited. The scanner keeps partially-built
//! collections on an explicit heap frame stack rather than the Rust call
//! stack, so `[[[...]]]` is bounded by memory the way OTP's own term
//! decoder is. `ei`'s C scanner recurses and overflows its stack on such
//! input; that is a divergence in erly's favour, not a grammar
//! difference -- the accepted surface is unchanged.

mod error;
mod probe;
mod scan;

pub use error::{ParseError, ParseErrorKind};
pub use probe::probe;
pub use scan::Parsed;

// Re-export Term so callers can use it without importing the root.
pub use crate::Term;

/// Parse a single `ei_format` term from the front of `bytes`.
///
/// Returns the parsed [`Parsed`] (the term plus consumed and trailing
/// byte counts) on success, or a typed [`ParseError`] on rejection.
/// Bytes after the scanner's cursor are not an error: the scanner
/// returns after one term and `erl_call` ignores the rest. The cursor
/// measure can leave float exponent bytes trailing even though they
/// shaped the value; see [`Parsed::trailing`].
pub fn parse_term(bytes: &[u8]) -> Result<Parsed, ParseError> {
    scan::parse(bytes)
}

/// Parse a single `ei_format` term, discarding the trailing-byte
/// count.
///
/// Convenience for callers that only want the term. Trailing bytes are
/// still not rejected (that would diverge from `erl_call`); callers
/// wanting strict single-term semantics use [`parse_term`] and inspect
/// [`Parsed::trailing`].
pub fn parse_term_only(bytes: &[u8]) -> Result<Term, ParseError> {
    scan::parse(bytes).map(|p| p.term)
}
