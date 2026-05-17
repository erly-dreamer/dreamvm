//! Typed view over BEAM-ecosystem project lock files.
//!
//! Two entry points -- one per format. Both produce a shared [`Lockfile`] value
//! containing locked packages with versions, sources, and (where available)
//! checksums. Consumers decide nothing about reachability, checksum correctness,
//! or cycle detection; this crate surfaces the *shape* of the lock file.
//!
//! # Entry points
//!
//! - [`parse_rebar_lock`]: parse a `rebar.lock` (Erlang term file).
//! - [`parse_mix_lock`]: parse a `mix.lock` (Elixir map literal).
//!
//! # Consumer profile
//!
//! Security-audit tools that need pinned dep versions without invoking a
//! build tool as a subprocess; SBOM exporters; reproducibility checkers that
//! compare lock files across environments or CI runs.
//!
//! # Design notes
//!
//! Two entry points rather than a format-auto-detect function: the formats are
//! syntactically incompatible and the wrong-format error shape would be ugly.
//! Tool builders dispatching on filename pass to the right entry point.
//!
//! `level` and `repo` are `Option` because rebar3 has level but no repo and
//! mix has repo but no level; `Option` carries that format asymmetry honestly
//! without the consumer needing to track which format the value came from.
//!
//! `checksum_outer` / `checksum_inner` for rebar3 entries are populated from
//! the optional `pkg_hash` / `pkg_hash_ext` second top-level term when present
//! and well-formed; absent or malformed second terms leave them `None`.
//!
//! Layer 4 per ADR 0001 (depends on `rizer-etf`, `rizer-erl-term`,
//! `rizer-source`). Sans-io per ADR 0002. No `unsafe`.
//!
//! See `docs/crates/rizer-project-lock.md` for the full scope, performance
//! budget, test strategy, and open questions.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod error;
mod mix;
mod rebar;
mod types;

pub use error::{LockfileError, TermDescription};
pub use types::{LockedPackage, Lockfile, PackageSource};

/// Parse raw `rebar.lock` bytes into a typed [`Lockfile`].
///
/// Accepts the `file:consult/1`-shaped byte sequence that `rebar3` writes.
/// Two top-level shapes are supported:
///
/// - The canonical versioned form `{Vsn, [DepEntry]}` (hex-only or mixed
///   projects with `pkg_hash` / `pkg_hash_ext` attrs); `format_version` is
///   `Some(Vsn)`.
/// - The "beta" bare-list form `[DepEntry, ...]` (git-only, path-only, or
///   any project without hash attrs); `format_version` is `None`. Per
///   `rebar_config:write_lock_file/2`, rebar3 emits whichever shape its
///   internal `NewLocks` value happens to be.
///
/// In both shapes each dep is `{Name, Source, Level}`. When an optional
/// second top-level term (the `pkg_hash` / `pkg_hash_ext` list) is present
/// and well-formed, `checksum_outer` and `checksum_inner` are populated from
/// it. An absent or malformed second term leaves checksums as `None`
/// (best-effort enrichment; the parse never fails due to a missing term).
///
/// The degenerate `[].` form (empty dep list) parses to
/// `Lockfile { format_version: None, packages: vec![] }`.
///
/// Unknown source tags (anything other than `pkg`, `git`, `git_subdir`)
/// surface as [`PackageSource::Unrecognised`] rather than errors.
pub fn parse_rebar_lock(bytes: &[u8]) -> Result<Lockfile, LockfileError> {
    rebar::parse_rebar_lock(bytes)
}

/// Parse raw `mix.lock` bytes into a typed [`Lockfile`].
///
/// Accepts the Elixir map literal that `mix deps.get` writes (per
/// `Mix.Dep.Lock.write/2`). The format is the keyword-list-style
/// `%{ "name": {:tag, ...}, ... }` -- note the `:` separator, not `=>`.
/// `format_version` is always `None` (mix.lock carries no per-file
/// version header).
///
/// Hex entries (`{:hex, ...}`) are decoded into [`PackageSource::Hex`] with
/// `checksum_outer` (position 3) and `checksum_inner` (position 7) populated.
/// Git entries (`{:git, ...}`) are decoded into [`PackageSource::Git`].
/// Entries with other source tags surface as [`PackageSource::Unrecognised`].
///
/// An empty `%{}` parses to `Lockfile { format_version: None, packages: vec![] }`.
pub fn parse_mix_lock(bytes: &[u8]) -> Result<Lockfile, LockfileError> {
    mix::parse_mix_lock(bytes)
}
