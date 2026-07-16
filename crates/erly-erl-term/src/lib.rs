//! Parse the `file:consult/1`-acceptable subset of Erlang source text
//! into [`erly_etf::Term`] values.
//!
//! Hand the parser bytes from a `.appup`, `.rel`, `.app`, or any other
//! file that Erlang's `file:consult/1` accepts, and get back typed
//! [`Term`] values in the same shape the rest of the erly ecosystem
//! uses. No conversion is needed before passing the result to a
//! caller's `from_term` entry point.
//!
//! ## Quick start
//!
//! ```
//! use erly_erl_term::{parse_terms, print_terms};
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
//! char literals, tuples, lists, maps, and binaries. Variables,
//! records, macros, and expression-level syntax are rejected because
//! term files do not use them.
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
//! - [`erly_etf`] - provides the [`Term`] value type this crate
//!   returns. The same type the ETF decoder produces.
//! - [`erly_symbols`] - provides the [`Atom`](erly_symbols::Atom)
//!   carried by `Term::Atom`.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: no sockets, no runtime, no threads, no logging. The parser
//! is a single linear pass over the input bytes; callers typically
//! parse one source file per artefact per analysis pass.
//!
//! Input must be valid UTF-8; latin-1 source bytes are rejected. The
//! accepted surface is exactly what `file:consult/1` accepts: records
//! (`#name{...}`), variables, and expression-level syntax (`1 + 2`,
//! function calls) are rejected with
//! [`ParseErrorKind::UnsupportedSyntax`]. The full binary-segment
//! specifier set is supported: the `integer`, `float`, `binary`,
//! `bytes`, `bitstring`, `bits`, `utf8`, `utf16`, and `utf32` types;
//! `signed` / `unsigned` signedness; `big` / `little` / `native`
//! endianness; `unit:N`; and non-byte-aligned sizes (which produce a
//! [`Term::BitBinary`](erly_etf::Term::BitBinary)). The one deferred
//! corner is `little` / `native` endianness combined with a size that
//! is greater than eight bits and not a multiple of eight; it surfaces
//! [`ParseErrorKind::BadBinarySegment`].

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod parse;
mod print;
mod probe;
mod tokenize;

pub use error::{ParseError, ParseErrorKind};
pub use parse::{parse_term, parse_terms};
pub use print::{print_term, print_terms};
pub use probe::probe;

// Re-export Term so callers can use it without importing erly-etf directly.
pub use erly_etf::Term;
