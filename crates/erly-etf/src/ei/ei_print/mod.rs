//! Format a [`crate::Term`] as the text OTP's `erl_call` tool
//! prints for an RPC result term. The output follows what `erl_call`
//! emits by calling `ei_print_term` on the reply buffer, so a Rust
//! client that wants its log lines to read like `erl_call`'s can drop
//! a [`Term`] straight into [`print_term`]; the limitations below
//! record where the bytes differ. The claim is scoped to canonical
//! typed representations: a [`Term`] loses the list-versus-string
//! wire tag, so the dispatch is re-derived with the erly-etf encoder
//! heuristic ("The string-vs-list dispatch"), and a native record,
//! which `ei_print_term` cannot represent at all, renders as the
//! documented `#Record{...}` fallback shape instead.
//!
//! ## Quick start
//!
//! ```
//! use erly_etf::ei::ei_print::{print_term, Term};
//! use erly_symbols::Atom;
//!
//! let reply = Term::Tuple(vec![
//!     Term::Atom(Atom::known("ok")),
//!     Term::List {
//!         elements: b"hi".iter().map(|&b| Term::SmallInteger(b)).collect(),
//!         tail: Box::new(Term::Nil),
//!     },
//! ]);
//!
//! // The byte list prints as a quoted string: see Background below.
//! assert_eq!(print_term(&reply), "{ok, \"hi\"}");
//! ```
//!
//! ## Background
//!
//! `ei_print_term` is OTP's `ei` C library's own text formatter, not
//! the richer `io_lib:print` the Erlang shell uses
//! (`io:format("~p")`). A caller that wants the same text `erl_call`
//! prints must reproduce its quirks rather than "improve" them:
//!
//! - Floats render through C `printf("%f")`: always six fractional
//!   digits (`1.0` -> `1.000000`), never the shortest round-trip form.
//! - Binaries print as `#Bin<1,2,3>` (decimal bytes, truncated past 30
//!   bytes with a trailing `,...`), not `<<1,2,3>>`.
//! - Bitstrings print as `#Bits<...>` with the trailing partial byte
//!   as `value:bits`.
//! - Pids print as `<node.num.serial>`, ports as `#Port<id.creation>`,
//!   refs as `#Ref<n0.n1...>`: `ei`'s shapes, not the shell's.
//! - Funs print as `fun M:F/A` (export) or `#Fun{M.index.uniq}`
//!   (closure).
//! - Atoms single-quote iff the first char is not lowercase or any
//!   char is not `[A-Za-z0-9_@]`: `ei`'s rule (`!islower` plus
//!   `isalnum || _ || @`), narrower than the Erlang lexer's. Atom
//!   names render as Rust text, so the emitted bytes differ from
//!   `libei`'s wherever a name is not plain ASCII: this writer keeps
//!   UTF-8 bytes and embedded NULs, while `libei` writes Latin-1
//!   bytes, stops at the first NUL, and refuses codepoints beyond
//!   Latin-1.
//! - Identity words (`pid.num`, `pid.serial`, `port.id`,
//!   `port.creation`, ref words) print with C's signed `%d`, so a
//!   32-bit word with bit 31 set renders negative.
//!
//! ## The string-vs-list dispatch
//!
//! `ei_print_term` walks ENCODED ETF bytes and dispatches on the wire
//! tag: a `STRING_EXT` prints as `"..."`, a `LIST_EXT` of the same
//! bytes prints as `[...]`. [`crate::Term`] loses that tag (both
//! decode to `Term::List` of `Term::SmallInteger`). This crate
//! reproduces the dispatch by applying `erly-etf`'s own encoder
//! heuristic: a non-empty proper list whose elements are all
//! `SmallInteger` and whose length fits in `u16` is exactly what would
//! round-trip through `STRING_EXT`, so it prints as a quoted string;
//! everything else prints as a bracketed list.
//!
//! ## Main entry points
//!
//! - [`print_term`] - allocate a `String` with the text `erl_call`
//!   prints (no trailing newline; `erl_call` adds its own), within the
//!   limitations above.
//! - [`write_term`] - write into an existing `fmt::Write` sink,
//!   avoiding the separate output `String`; traversal of compound
//!   terms still allocates internal frame state.
//!
//! ## Related crates
//!
//! - [`crate`] - provides the [`crate::Term`] value type this
//!   module formats, plus the encoder whose `STRING_EXT` heuristic
//!   drives the string-vs-list dispatch.
//! - [`erly_symbols`] - provides the identity types
//!   ([`Pid`](erly_symbols::Pid), [`Port`](erly_symbols::Port),
//!   [`Ref`](erly_symbols::Ref)) carried by [`crate::Term`].
//! - [`crate::ei::ei_term`] - the companion direction: parses the
//!   `ei_format` argument dialect that `erl_call` reads on its `-a`
//!   flag into a [`crate::Term`]. It is a separate grammar, not a
//!   guaranteed inverse of this printer for every output shape.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: no sockets, no runtime, no threads, no logging. [`print_term`]
//! owns its own allocation; [`write_term`] writes into a caller-supplied
//! sink and fails only when that sink returns an error.
//!
//! Shape rendering is pinned by a differential oracle: a C harness
//! compiled against the pinned OTP `libei` drove the real
//! `ei_print_term` over a curated corpus of typed terms, recorded in
//! `tests/fixtures/ei_print_oracle.toml` and replayed by
//! `tests/suite/ei_print_oracle.rs` with byte-for-byte comparisons.
//! The oracle covers successful renderings of those recorded shapes;
//! it does not enumerate every input wire spelling for a shape, and
//! the native-record fallback has no `ei_print_term` counterpart to
//! compare against. The signed-char `\xffffffNN` string escapes and
//! the signed-`%d` identity-word renderings come from that oracle,
//! not from a re-derivation of the C source. A byte-exact atom
//! rendering would belong with the `erl_call` consumer, which owns
//! the wire-side Latin-1 conversion.

use std::fmt;

mod render;

// Re-export Term so callers can use it without importing the root.
pub use crate::Term;

/// Format `term` to the text `erl_call` prints for it, within the
/// module's documented limitations.
///
/// Returns a freshly allocated `String` with no trailing newline
/// (`erl_call` adds its own). To write into an existing sink instead,
/// use [`write_term`].
pub fn print_term(term: &Term) -> String {
    let mut out = String::new();
    // Writing into a String is infallible; the only fmt::Error source
    // is the sink, and String's Write never errors.
    let _ = render::write_term(&mut out, term);
    out
}

/// Write the `ei_print_term` rendering of `term` into `out`.
///
/// The variant of [`print_term`] for callers that already hold a
/// `fmt::Write` sink: it avoids allocating a separate output `String`,
/// while traversal of compound terms still allocates internal frame
/// state. Propagates the sink's [`fmt::Error`]; never fails for any
/// other reason.
pub fn write_term<W: fmt::Write>(out: &mut W, term: &Term) -> fmt::Result {
    render::write_term(out, term)
}
