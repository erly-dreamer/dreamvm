//! Decode Erlang's Core Erlang intermediate representation into typed
//! Rust values, and render those values back to Core Erlang source text.
//!
//! ## Quick start
//!
//! ```
//! use erly_syntax::core_erlang::{from_term, render};
//! use erly_etf::Term;
//! use erly_symbols::Atom;
//!
//! // A minimal c_module term as produced by
//! // compile:forms(Forms, [to_core, binary]) then term_to_binary/1:
//! //   {c_module, Anno, Name, Exports, Attrs, Defs}
//! let name = Term::Tuple(vec![
//!     Term::Atom(Atom::known("c_literal")),
//!     Term::Nil,
//!     Term::Atom(Atom::known("my_mod")),
//! ]);
//! let module_term = Term::Tuple(vec![
//!     Term::Atom(Atom::known("c_module")),
//!     Term::Nil, // anno
//!     name,
//!     Term::Nil, // exports
//!     Term::Nil, // attrs
//!     Term::Nil, // defs
//! ]);
//!
//! let module = from_term(&module_term).unwrap();
//! assert!(render(&module).unwrap().starts_with("module 'my_mod'"));
//! ```
//!
//! ## Background
//!
//! Core Erlang is the simplified syntactic form the OTP compiler emits
//! between the Erlang abstract format and Kernel Erlang. It is closer
//! to lambda calculus than to Erlang source: explicit binding, no
//! implicit guards, expressions and patterns share one syntactic
//! category, and all functions take a fixed arity.
//!
//! If you are coming from Rust and have not worked with the BEAM:
//! think of Core Erlang as a de-sugared IR the compiler uses for
//! transformations, similar in role to LLVM IR for Clang. The shape
//! decoded here is exactly what OTP's `core_pp.erl` pretty-prints when
//! you pass `[to_core]` to `compile:forms/2`.
//!
//! ## Main entry points
//!
//! - [`from_term`] - decode a `&erly_etf::Term` into a typed [`Module`].
//! - [`render`] - pretty-print a [`Module`] as Core Erlang source text.
//!   Returns an error for values that cannot be represented in their text
//!   position. For example, a map is an expression but an attribute
//!   requires a constant.
//! - [`Module`], [`Cerl`], and the `C*` structs in [`types`] - the
//!   typed tree. Every node mirrors a record in OTP's
//!   `core_parse.hrl`.
//! - [`CoreErlangError`] - typed errors for malformed input.
//!
//! ## Related crates
//!
//! - `erly-etf` - decodes the `term_to_binary/1` bytes into the
//!   `erly_etf::Term` values this crate consumes.
//! - `erly-symbols` - identity types (`erly_symbols::Atom`) carried by
//!   the tree.
//!
//! ## Runtime stance and limitations
//!
//! Decoding and rendering run in memory and return [`CoreErlangError`]
//! for unsupported shapes they encounter. Decoding, rendering, and
//! dropping a [`Module`] all recurse once per nested cerl node. Decoding
//! rejects nodes nested past [`MAX_NESTING_DEPTH`](crate::MAX_NESTING_DEPTH),
//! and within that bound all three fit a
//! [`READER_STACK_SIZE`](crate::READER_STACK_SIZE) thread. The term inside
//! a `c_literal` is not counted and renders recursively too, so a very
//! deeply nested literal still needs a deeper stack. A tree built by hand
//! is not checked.
//!
//! The crate decodes the ETF representation of Core Erlang; it does
//! not parse Core Erlang source text. [`render`]'s layout matches
//! `core_pp.erl`'s clean-mode formatting best-effort; byte-for-byte
//! identity across OTP versions is not guaranteed. The crate's oracle
//! tests compile the rendered fixtures through OTP's own
//! `core_scan` / `core_parse` / `from_core` path. One exception sits
//! outside that guarantee; see [`render`]'s error docs: a `c_opaque` node
//! renders as a `%% Opaque: ...` diagnostic comment (the same convention
//! `core_pp.erl` uses) rather than a Core expression, so a module
//! containing one is diagnostic output, not compilable Core.

#![deny(clippy::unwrap_used, clippy::panic)]

pub mod error;
mod parse_term;
mod print;
pub mod types;

// The term vocabulary this crate parses over and hands back:
// `from_term` takes a `Term`, `CLiteral::val` carries one,
// `VarName::BigInt` a `BigInt`, and every name is an `Atom`.
pub use erly_etf::{BigInt, Term};
pub use erly_symbols::Atom;

pub use error::CoreErlangError;
pub use print::render;
pub use types::{
    Anno, CAlias, CApply, CBinary, CBitstr, CCall, CCase, CCatch, CClause, CCons, CFun, CLet,
    CLetrec, CLiteral, CMap, CMapPair, COpaque, CPrimop, CReceive, CRecord, CRecordPair, CSeq,
    CTry, CTuple, CValues, CVar, Cerl, FunctionName, Module, VarName,
};

/// Decode a `erly_etf::Term` into a typed [`Module`].
///
/// The input must be a `c_module` 6-tuple
/// `{c_module, Anno, Name, Exports, Attrs, Defs}` as produced by
/// `compile:forms(Forms, [to_core, binary])` and serialised via
/// `term_to_binary/1`. See the module-level quick start above for a
/// worked example.
///
/// Decoding checks each node's shape and the record kind its field
/// requires (a definition is a `c_fun`, a `case` clause is a `c_clause`,
/// an attribute value is a `c_literal`). It does not check the module as
/// a program: that exports name defined functions, that a definition's
/// arity matches its `fun`, or that variables are bound. OTP's `core_lint`
/// performs those checks.
///
/// # Errors
///
/// - [`CoreErlangError::NotCoreModule`]: the top-level term is not a
///   valid `c_module` 6-tuple.
/// - [`CoreErlangError::BadShape`]: a cerl node has the wrong tag,
///   arity, field shape, or record kind for its field.
/// - [`CoreErlangError::NestingTooDeep`]: cerl nodes nest deeper than
///   [`MAX_NESTING_DEPTH`](crate::MAX_NESTING_DEPTH).
/// - [`CoreErlangError::NotLiteralAtom`]: a slot that must carry a
///   literal atom (e.g. the module name) carried a different term.
/// - [`CoreErlangError::NotBoolean`]: a boolean field carried a
///   non-boolean value.
pub fn from_term(term: &erly_etf::Term) -> Result<Module, CoreErlangError> {
    parse_term::from_term(term)
}
