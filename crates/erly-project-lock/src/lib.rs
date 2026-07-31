//! Parse BEAM-ecosystem project lock files into typed values.
//!
//! Two entry points, one per format. Both return a shared [`Lockfile`]
//! holding the locked packages with their versions, sources, and (where
//! the format records them) checksums. The crate reports the shape of
//! the lock file; it does not decide reachability, validate checksums
//! against a registry, or resolve dependency cycles.
//!
//! ## Quick start
//!
//! ```
//! use erly_project_lock::{parse_rebar_lock, PackageSource};
//!
//! // A minimal rebar.lock pinning a single hex package.
//! let bytes = br#"{"1.2.0",
//! [{<<"recon">>,{pkg,<<"recon">>,<<"2.5.6">>},0}]}."#;
//!
//! let lockfile = parse_rebar_lock(bytes).expect("valid rebar.lock");
//! assert_eq!(lockfile.format_version.as_deref(), Some("1.2.0"));
//!
//! let pkg = &lockfile.packages[0];
//! assert_eq!(pkg.name, "recon");
//! assert_eq!(pkg.level, Some(0));
//! match &pkg.source {
//!     PackageSource::Hex { package, version, .. } => {
//!         assert_eq!(package, "recon");
//!         assert_eq!(version, "2.5.6");
//!     }
//!     other => panic!("expected Hex, got {other:?}"),
//! }
//! ```
//!
//! ## Background
//!
//! Two build tools dominate the BEAM ecosystem, and each writes its own
//! lock file format:
//!
//! - **rebar3** (Erlang) writes `rebar.lock`, an Erlang term file
//!   consumed by `file:consult/1`. Each dependency is a
//!   `{Name, Source, Level}` tuple, and an optional second term
//!   carries hex checksums.
//! - **mix** (Elixir) writes `mix.lock`, an Elixir map literal of the
//!   form `%{ "name" => {:hex, ...} }`. Each value is a tuple whose
//!   first element names the source kind (`hex`, `git`, ...).
//!
//! Both formats encode the same idea: a pinned dependency set with
//! checksums for reproducible builds. The field shapes differ, so
//! [`Lockfile`] and [`LockedPackage`] expose the common subset through
//! `Option` fields that are `None` when the source format does not
//! record a value.
//!
//! ## Main entry points
//!
//! - [`parse_rebar_lock`] - decode a `rebar.lock` byte slice.
//! - [`parse_mix_lock`] - decode a `mix.lock` byte slice.
//! - [`Lockfile`] - the parsed file: an optional version string and a
//!   vector of [`LockedPackage`] entries in source order.
//! - [`PackageSource`] - tagged union of package sources (`Hex`, `Git`,
//!   `Unrecognised`).
//! - [`LockfileError`] - typed errors for each failure mode.
//!
//! ## Related crates
//!
//! - [`erly_etf`] - Erlang external term format. `rebar.lock` entries
//!   are decoded through its [`Term`](erly_etf::Term) type.
//! - `erly-erl-term` - the Erlang term-file parser used for rebar.lock.
//! - `erly-source` - the tree-sitter front end used to walk mix.lock's
//!   Elixir syntax.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: no sockets, no runtime, no threads, no I/O. Both parsers
//! take a byte slice and return owned values.
//!
//! The crate does not validate checksums against a registry, resolve
//! transitive dependencies, or auto-detect the format. The two formats
//! are syntactically incompatible; callers dispatch on filename to the
//! right entry point.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod error;
mod mix;
mod rebar;
mod types;

pub use error::{LockfileError, TermDescription};
pub use types::{LockedPackage, Lockfile, PackageSource};

// Re-export the typed `#[source]` types carried by the parse-failure
// variants so callers can name them without adding `erly-erl-term` or
// `erly-source` as direct dependencies. Both upstream types are named
// `ParseError`, so each is aliased to the format it belongs to;
// `LockfileError::{RebarParse, MixSyntax}` name them in that order.
pub use erly_erl_term::ParseError as ErlTermParseError;
pub use erly_source::ParseError as SourceParseError;

/// Parse raw `rebar.lock` bytes into a typed [`Lockfile`].
///
/// Accepts the `file:consult/1`-shaped byte sequence that `rebar3`
/// writes. Two top-level shapes are supported:
///
/// - The canonical versioned form `{Vsn, [DepEntry]}` (hex-only or
///   mixed projects with `pkg_hash` / `pkg_hash_ext` attrs);
///   `format_version` is `Some(Vsn)`.
/// - The bare-list form `[DepEntry, ...]` (git-only, path-only, or any
///   project without hash attrs); `format_version` is `None`. `rebar3`
///   emits whichever shape its lock-state value happens to take.
///
/// In both shapes each dep is `{Name, Source, Level}`. When an optional
/// second top-level term (the `pkg_hash` / `pkg_hash_ext` list) is
/// present and well-formed, `checksum_inner` (from `pkg_hash`) and
/// `checksum_outer` (from `pkg_hash_ext`) are populated from it.
/// An absent or malformed second term leaves
/// checksums as `None`; the parse never fails due to a missing second
/// term.
///
/// The degenerate `[].` form (empty dep list) parses to
/// `Lockfile { format_version: None, packages: vec![] }`.
///
/// Unknown source tags (anything other than `pkg`, `git`, `git_subdir`)
/// surface as [`PackageSource::Unrecognised`] rather than errors.
///
/// # Errors
///
/// Returns [`LockfileError::RebarParse`] when the bytes are not a valid
/// Erlang term sequence, [`LockfileError::NotLockfileTuple`] when the
/// top-level term is neither a 2-tuple nor a list, and
/// [`LockfileError::BadDepEntry`] when a dep entry is malformed.
pub fn parse_rebar_lock(bytes: &[u8]) -> Result<Lockfile, LockfileError> {
    rebar::parse_rebar_lock(bytes)
}

/// Parse raw `mix.lock` bytes into a typed [`Lockfile`].
///
/// Accepts the Elixir map literal that `mix deps.get` writes. Both
/// map-key syntaxes parse identically: the keyword-list form
/// `%{ "name": {:tag, ...} }` and the fat-arrow form
/// `%{ "name" => {:tag, ...} }`. `format_version` is always `None`
/// (mix.lock carries no per-file version header).
///
/// Hex entries (`{:hex, ...}`) decode into [`PackageSource::Hex`] with
/// `checksum_inner` (position 3) and `checksum_outer` (position 7)
/// populated. Git entries (`{:git, ...}`) decode into
/// [`PackageSource::Git`]. Entries with other source tags surface as
/// [`PackageSource::Unrecognised`].
///
/// An empty `%{}` parses to
/// `Lockfile { format_version: None, packages: vec![] }`.
///
/// # Errors
///
/// Returns [`LockfileError::MixUtf8`] when the bytes are not valid UTF-8,
/// [`LockfileError::MixSyntax`] when the input is not valid Elixir
/// syntax, [`LockfileError::NotMixMap`] when the top-level expression is
/// not a map literal, and [`LockfileError::BadMixEntry`] when an entry
/// tuple is malformed.
pub fn parse_mix_lock(bytes: &[u8]) -> Result<Lockfile, LockfileError> {
    mix::parse_mix_lock(bytes)
}
