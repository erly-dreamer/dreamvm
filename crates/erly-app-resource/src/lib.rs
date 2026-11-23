//! View over Erlang `.app` resource file term shapes.
//!
//! An `.app` (or `.app.src`) file contains one Erlang term:
//! `{application, Name, Properties}`. This crate accepts that term (as a
//! [`erly_etf::Term`] or raw source bytes), validates its structure, and
//! returns a typed [`App`] value with each property decoded into a named
//! field. Unrecognized vendor-specific properties flow into [`App::other`]
//! so callers receive the full source without lossy projection.
//!
//! ## Quick start
//!
//! ```
//! use erly_app_resource::from_source_bytes;
//! use erly_symbols::Atom;
//!
//! let src = b"\
//! {application, my_app,
//!  [{description, \"my app\"},
//!   {vsn, \"1.0.0\"},
//!   {modules, [my_app_app, my_app_server]},
//!   {registered, [my_app_server]},
//!   {applications, [kernel, stdlib]},
//!   {mod, {my_app_app, []}},
//!   {env, [{port, 8080}]}]}.";
//!
//! let app = from_source_bytes(src).unwrap();
//! assert_eq!(app.name, Atom::known("my_app"));
//! assert_eq!(app.modules.len(), 2);
//! assert!(app.mod_callback.is_some());
//! ```
//!
//! ## Background
//!
//! Every OTP application ships a `.app` resource file declaring its name,
//! version, modules, dependencies, and start callback. The VM and release
//! tools read these files (via Erlang's `file:consult/1`) to build start
//! orders and detect missing dependencies. If you are coming from Rust and
//! have not worked with Erlang releases: a `.app` file plays the role a
//! `package.json` or `Cargo.toml` manifest plays in other ecosystems, but
//! the value is one Erlang term rather than a structured document.
//!
//! ## Main entry points
//!
//! - [`from_source_bytes`]: parse `.app` or `.app.src` source bytes
//!   directly. This is the typical case, since `.app` files ship as text.
//! - [`from_term`]: parse a `Term` into an [`App`]. Use this when you
//!   already have the term decoded (for example extracted from a release
//!   archive by `erly-release`). It consumes the term.
//! - [`App::to_packed_term`]: materialize the normalized
//!   `{application, Name, Properties}` [`Term`] (with defaults filled and
//!   `start_phases`, `mod`, `runtime_dependencies`, and vendor keys
//!   preserved) expected by `application_controller` and release packers.
//! - [`render`]: pretty-print an [`App`] back to source-level Erlang.
//! - [`App`]: the typed value; each property is a named field.
//!
//! Library applications (no `mod` callback) surface `mod_callback: None`.
//! The degenerate `{mod, []}` convention some OTP applications use also
//! surfaces as `None`.
//!
//! ## Related crates
//!
//! - [`erly_etf`] - the [`erly_etf::Term`] value type these views decode
//!   from.
//! - [`erly_symbols`] - identity types ([`erly_symbols::Atom`]) carried by
//!   [`App`].
//! - `erly-erl-term` - the source-text parser used by [`from_source_bytes`].
//! - `erly-appup`, `erly-relup`, `erly-release` - sibling view crates over
//!   other OTP release-shape files.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: no sockets, no runtime, no threads, no logging. Public types
//! are `Send + Sync + 'static`; no value borrows from the input `Term`.
//!
//! The crate captures the *shape* of a resource file. It does not validate
//! that declared `applications` dependencies are satisfiable, that listed
//! `modules` exist on disk, or that a declared `mod` callback can actually
//! start. `runtime_dependencies` entries are carried as raw strings
//! (`"AppName-X.Y"`); typed parsing into `(application, version)` pairs is
//! not performed.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub(crate) mod parse;
mod print;
mod types;

pub mod error;

pub use error::{AppResourceError, TermDescription};

// Re-export the typed `#[source]` carried by
// `AppResourceError::SourceParse` so callers can name it without taking a
// direct dependency on `erly-erl-term`. Aliased to the format it belongs
// to, following `erly-project-lock`: bare `ParseError` at this root would
// read as "the .app resource failed to parse", when what failed is the
// Erlang term syntax underneath it.
pub use erly_erl_term::ParseError as ErlTermParseError;

// The term vocabulary this crate parses over and hands back:
// `from_term` takes a `Term`, `ModCallback::args` carries one, and
// `App::modules` (and every other name in the resource) is an `Atom`.
pub use erly_etf::Term;
pub use erly_symbols::Atom;

pub use print::render;
pub use types::{App, MaxLimit, ModCallback, StartPhase, Vsn};

/// Parse a [`erly_etf::Term`] into a typed [`App`].
///
/// The input must be the single term from an Erlang `.app` or `.app.src`
/// file: a 3-tuple `{application, Name, Properties}` as produced by
/// `file:consult/1` (or re-encoded as ETF for offline consumption). All
/// recognised property keys are decoded into typed fields; unrecognised
/// keys flow into [`App::other`] in source order.
///
/// Takes the term by value so the parser can move the property values it
/// keeps -- `env`, `start_phases` args, the `mod` callback args, and
/// everything landing in [`App::other`] are arbitrary user terms -- rather
/// than deep-copying each one. Callers who need the input term afterwards
/// clone before calling. Same contract as `erly_erl_ast::parse_forms`.
///
/// Errors carry no source positions; `.app` terms have none.
pub fn from_term(term: erly_etf::Term) -> Result<App, AppResourceError> {
    parse::from_term(term)
}

/// Parse `.app` or `.app.src` source bytes directly into a typed [`App`].
///
/// Composes [`erly_erl_term::parse_term`] with [`from_term`]. Source-level
/// parse failures from the term parser surface as
/// [`AppResourceError::SourceParse`]; structural errors from the app-resource
/// shape validation surface as the other variants.
pub fn from_source_bytes(bytes: &[u8]) -> Result<App, AppResourceError> {
    parse::from_source_bytes(bytes)
}
