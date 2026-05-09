//! Typed view over Erlang's Core Erlang intermediate representation.
//!
//! Core Erlang is the simplified syntactic form the OTP compiler emits between
//! the abstract format and Kernel Erlang. It is closer to lambda calculus than
//! to Erlang source: explicit binding, no implicit guards, expressions and
//! patterns share one syntactic category, and all functions take a fixed arity.
//!
//! # v0.1 scope: ETF-only ingestion
//!
//! v0.1 ships one entry point:
//!
//! - [`from_term`]: decode a `&rizer_etf::Term` (the natural input from
//!   `compile:forms(_, [to_core, binary])` and then `term_to_binary/1`).
//! - [`render`]: pretty-print a [`Module`] as Core Erlang source text matching
//!   `core_pp.erl`'s output (best-effort; for human inspection).
//!
//! The text parser (`from_source_bytes`) is deferred to a follow-on release.
//! See `docs/crates/rizer-core-erlang.md` for the engineering reason and the
//! full scope doc.
//!
//! # Design notes
//!
//! The crate mirrors cerl's single-category design: one [`Cerl`] enum covers
//! expressions, patterns, and guards; context is determined by position. See
//! `docs/crates/rizer-core-erlang.md` for the full scope doc, performance
//! budget, and out-of-scope items.
//!
//! Layer 3 per ADR 0001 (depends on `rizer-symbols` and `rizer-etf`).
//! Sans-io per ADR 0002. No `unsafe`. No panics on user input.

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![deny(clippy::unwrap_used, clippy::panic)]

pub mod error;
mod parse_term;
mod print;
pub mod types;

pub use error::CoreErlangError;
pub use print::render;
pub use types::{
    Anno, CAlias, CApply, CBinary, CBitstr, CCall, CCase, CCatch, CClause, CCons, CFun, CLet,
    CLetrec, CLiteral, CMap, CMapPair, COpaque, CPrimop, CReceive, CRecord, CRecordPair, CSeq,
    CTry, CTuple, CValues, CVar, Cerl, FunctionName, Module, VarName,
};

/// Decode a [`rizer_etf::Term`] into a typed [`Module`].
///
/// The input must be a `c_module` 6-tuple `{c_module, Anno, Name, Exports,
/// Attrs, Defs}` as produced by `compile:forms(Forms, [to_core, binary])`
/// and serialised via `term_to_binary/1`.
///
/// Returns [`CoreErlangError::NotCoreModule`] if the top-level term is not a
/// valid `c_module` tuple. All other structural errors surface as
/// [`CoreErlangError::BadShape`] or [`CoreErlangError::NotBoolean`].
///
/// # Examples
///
/// ```no_run
/// # use rizer_core_erlang::{from_term, CoreErlangError};
/// # use rizer_etf::Term;
/// let term: Term = rizer_etf::decode_with_prefix(&[] /* your ETF bytes here */).unwrap();
/// match from_term(&term) {
///     Ok(module) => println!("module: {}", module.name.as_str()),
///     Err(e) => eprintln!("not a Core Erlang module: {e}"),
/// }
/// ```
pub fn from_term(term: &rizer_etf::Term) -> Result<Module, CoreErlangError> {
    parse_term::from_term(term)
}
