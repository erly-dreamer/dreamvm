//! Parse the `file:consult/1`-acceptable subset of Erlang source text
//! into [`Term`] values.
//!
//! Hand the parser bytes from a `.appup`, `.rel`, `.app`, or any other
//! file in the `file:consult/1`-acceptable subset, and get back typed
//! [`Term`] values in the same shape the rest of the erly ecosystem
//! uses. No conversion is needed before passing the result to a
//! caller's `from_term` entry point. Source OTP accepts can still be
//! rejected here by this parser's resource limits; see "Runtime stance
//! and limitations" below.
//!
//! ## Quick start
//!
//! ```
//! use erly_etf::consult::{parse_terms, print_terms};
//! use erly_etf::Term;
//! use erly_symbols::Atom;
//!
//! let src = b"{ok, \"hello\"}.\n";
//! let terms = parse_terms(src).unwrap();
//!
//! let expected = Term::Tuple(vec![
//!     Term::Atom(Atom::known("ok")),
//!     Term::List {
//!         elements: vec![
//!             Term::SmallInteger(b'h'),
//!             Term::SmallInteger(b'e'),
//!             Term::SmallInteger(b'l'),
//!             Term::SmallInteger(b'l'),
//!             Term::SmallInteger(b'o'),
//!         ],
//!         tail: Box::new(Term::Nil),
//!     },
//! ]);
//! assert_eq!(terms, vec![expected]);
//!
//! // `print_terms` round-trips any parser-producible list of terms.
//! let reprinted = print_terms(&terms);
//! assert_eq!(parse_terms(reprinted.as_bytes()).unwrap(), terms);
//! ```
//!
//! ## Background
//!
//! Erlang's `file:consult/1` reads a file as a sequence of Erlang
//! terms, each terminated by a period. The accepted surface is a
//! subset of full Erlang source: atoms, integers, floats, strings,
//! char literals, tuples, lists, maps, binaries, and external funs
//! (`fun M:F/A`, read as [`Term::Export`]). Variables, records, macros,
//! local funs, and expression-level syntax are rejected because term
//! files do not use them.
//!
//! If you are coming from Rust and have not worked with Erlang before:
//! a `.appup` or `.rel` file is text in this format, similar in role
//! to a Cargo manifest but expressed as Erlang data. Double-quoted
//! strings in Erlang are *charlists* (proper lists of integer
//! codepoints), not UTF-8 byte strings, which is why `"hello"` parses
//! to a list of `SmallInteger` values rather than a `Binary`.
//!
//! ## Main entry points
//!
//! - [`parse_terms`] - parse zero or more period-terminated terms in
//!   source order. Matches the shape `file:consult/1` produces.
//! - [`parse_term`] - parse exactly one period-terminated term;
//!   rejects empty input and trailing content with a typed error.
//! - [`parse_terms_from_binary`] - use the encoding scan OTP applies to source
//!   binaries such as the contents of `sys.config`.
//! - [`print_term`] / [`print_terms`] - pretty-print a [`Term`] back to
//!   Erlang source text. Round-trips any parser-producible value.
//! - [`probe`] - cheap byte-level check for whether the input looks
//!   like Erlang term source. Use it to route bytes when a tool reads
//!   several BEAM-adjacent text formats; run it last, after all
//!   binary-format probes, because it is deliberately permissive.
//! - [`ParseError`] - typed parse error carrying 1-indexed source line
//!   and column, plus a [`ParseErrorKind`] that distinguishes empty
//!   input, unexpected token, unterminated literal, unsupported
//!   syntax, and other failure modes.
//!
//! ## Related crates
//!
//! - [`crate`] - provides the [`Term`] value type this module
//!   returns. The same type the ETF decoder produces.
//! - [`erly_symbols`] - provides the [`Atom`](erly_symbols::Atom)
//!   carried by `Term::Atom`.
//!
//! ## Runtime stance and limitations
//!
//! The parser reads UTF-8 by default. An Erlang encoding declaration such
//! as `%% coding: latin-1` in a comment on either of the first two lines
//! selects Latin-1. File-oriented parsing scans the first 512 bytes for that
//! declaration. Map literals keep the last association for each exact
//! key, so integer `1` and float `1.0` remain distinct keys.
//!
//! Binary literals support integer, float, string, character, and nested
//! binary segment values, such as `<<<<1,2>>/binary, "ab":16>>`. A segment
//! size is a literal integer, a character, `undefined`, or `all`, optionally
//! in parentheses. Float values require `/float` and accept 16-, 32-, and
//! 64-bit sizes. The 1,048,576-bit cap on each explicitly sized segment,
//! counting every character's field in a string segment, is stricter than
//! OTP's limit. Unsupported segment forms return
//! [`ParseErrorKind::BadBinarySegment`].
//!
//! Based fractional floats (`16#ff.a`, which OTP reads as `255.625`) are
//! not implemented: the digits parse as a based integer and the fraction
//! makes the source a parse error.

mod error;
mod parse;
mod print;
mod probe;
mod tokenize;

pub use error::{ParseError, ParseErrorKind};
pub use parse::{parse_term, parse_terms, parse_terms_from_binary};
pub use print::{print_term, print_terms};
pub use probe::probe;

// Re-export Term so callers can use it without importing the root.
pub use crate::Term;
