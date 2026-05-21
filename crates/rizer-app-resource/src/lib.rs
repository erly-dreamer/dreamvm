//! View over Erlang `.app` resource file term shapes.
//!
//! An `.app` (or `.app.src`) file contains one Erlang term:
//! `{application, Name, Properties}`. This crate accepts that term (as a
//! [`rizer_etf::Term`] or raw source bytes), validates its structure, and
//! returns a typed [`App`] value with each property decoded into a named
//! field. Unrecognized vendor-specific properties flow into [`App::other`]
//! so consumers receive the full source without lossy projection.
//!
//! # Entry points
//!
//! - [`from_term`]: parse a `&Term` into an `App`.
//! - [`from_source_bytes`]: parse `.app` or `.app.src` source bytes directly.
//! - [`render`]: pretty-print an `App` as source-level Erlang.
//!
//! # Design notes
//!
//! Two input paths: callers with a parsed `Term` (e.g. from a release tarball
//! already decoded by `rizer-release`) use [`from_term`]; callers with raw
//! source bytes use [`from_source_bytes`], which composes `rizer-erl-term`'s
//! source parser with `from_term`. Both paths produce the same `App` value
//! for the same logical resource.
//!
//! Library applications (no `mod` callback) surface `mod_callback: None`.
//! The degenerate `{mod, []}` OTP convention also surfaces as `None`.
//!
//! Layer 3 per ADR 0001 (depends on `rizer-symbols`, `rizer-etf`,
//! `rizer-erl-term`). Sans-io per ADR 0002. No `unsafe`.
//!
//! See `docs/crates/rizer-app-resource.md` for the full scope, performance
//! budget, test strategy, and open questions.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub(crate) mod parse;
mod print;
mod types;

pub mod error;

pub use error::AppResourceError;
pub use print::render;
pub use types::{ApiSurface, App, ModCallback, StartPhase, Vsn};

/// Parse a [`rizer_etf::Term`] into a typed [`App`].
///
/// The input must be the single term from an Erlang `.app` or `.app.src`
/// file -- a 3-tuple `{application, Name, Properties}` as produced by
/// `file:consult/1` (or re-encoded as ETF for offline consumption). All
/// recognised property keys are decoded into typed fields; unrecognised
/// keys flow into [`App::other`] in source order.
///
/// Errors carry no source positions -- `.app` terms have none.
pub fn from_term(term: &rizer_etf::Term) -> Result<App, AppResourceError> {
    parse::from_term(term)
}

/// Parse `.app` or `.app.src` source bytes directly into a typed [`App`].
///
/// Composes [`rizer_erl_term::parse_term`] with [`from_term`]. Source-level
/// parse failures from the term parser surface as
/// [`AppResourceError::SourceParse`]; structural errors from the app-resource
/// shape validation surface as the other variants.
pub fn from_source_bytes(bytes: &[u8]) -> Result<App, AppResourceError> {
    parse::from_source_bytes(bytes)
}
