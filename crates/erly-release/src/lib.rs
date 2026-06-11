//! Walker over OTP release artefacts.
//!
//! Input is the raw bytes of a release tarball (a `.tar.gz` produced by
//! `systools:make_tar/2,3`, by rebar3's release task, or by Mix release);
//! output is a typed [`Release`] value enumerating the applications it
//! contains, their per-application BEAM modules, and the parsed release
//! resource (`.rel`) file, plus raw byte slices into the tarball for the
//! boot-script (`.script` / `.boot`), upgrade script (`relup`), and
//! runtime config (`sys.config`, `vm.args`).
//!
//! # Entry points
//!
//! - [`from_tarball_bytes`]: the primary entry. Takes
//!   **already-decompressed** (or natively uncompressed) tar bytes, walks
//!   the tar archive, and returns a typed [`Release`] borrowing the input
//!   slice. It does NOT auto-decompress; still-gzipped input is rejected
//!   with [`ReleaseError::GzipNotDecompressed`] (call
//!   [`decompress_if_gzip`] first).
//! - [`decompress_if_gzip`]: decompression helper. Auto-detects the gzip
//!   magic header and returns a `Cow` (borrowed for raw input, owned for
//!   gzip); the caller keeps the result alive and passes it to
//!   [`from_tarball_bytes`].
//! - [`from_rel_term`]: standalone `.rel` term-shape parser. Accepts a
//!   [`erly_etf::Term`] and returns a typed [`RelSpec`], independently of
//!   any tarball. Useful for tools that validate `.rel` files on their own.
//! - [`from_rel_source_bytes`]: parse `.rel` source bytes directly,
//!   composing `erly-erl-term`'s source parser with `from_rel_term`.
//!
//! # Lifetime design
//!
//! `Release<'a>` borrows byte slices from the **decompressed** bytes; those
//! bytes must remain alive for as long as the `Release` is in use.
//! `from_tarball_bytes` accepts `&[u8]` (already-decompressed bytes) and
//! returns a `Release<'_>` whose lifetime is tied to that slice.
//!
//! The idiomatic pattern when calling from the uncompressed tarball bytes:
//!
//! ```ignore
//! let decompressed = decompress_if_gzip(&raw_tarball_bytes)?;
//! let release = from_tarball_bytes(&decompressed)?;
//! // `release` borrows from `decompressed`; keep both alive.
//! ```
//!
//! An owned wrapper (`OwnedRelease`) that holds the decompressed bytes
//! internally is deferred until consumers surface ergonomics complaints.
//!
//! # Design notes
//!
//! This crate is concerned with the *shape* of the release, not its
//! *consistency*. It does not verify that every application referenced in the
//! `.rel` has a matching `lib/<App>-<Vsn>/` directory, or that any two
//! `.beam` files agree on module attributes. Consistency analysis belongs one
//! level up in a higher-layer HCR safety analyser or a hypothetical `erly-release-validator`.
//!
//! Sans-io per ADR 0002: `flate2` and `tar` are pure-data crates; neither
//! opens files or sockets. The crate takes `&[u8]` in and gives a typed
//! `Release<'a>` out. No `unsafe`, no panics on user input.
//!
//! Layer 3 per ADR 0001/0009 (depends on `erly-symbols`, `erly-etf`,
//! `erly-beam-format`, and `erly-appup`, all at layer 1--3).
//!
//! See `docs/crates/erly-release.md` for the full scope, trust model,
//! performance budget, test strategy, and open questions.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod rel;
mod types;
mod walk;

pub mod error;

pub use error::ReleaseError;
pub use rel::from_rel_term;
pub use types::{ApplicationDir, RelApplication, RelSpec, RelWarning, Release};
pub use walk::{decompress_if_gzip, from_tarball_bytes};

/// Parse `.rel` source bytes directly into a typed [`RelSpec`].
///
/// Composes [`erly_erl_term::parse_term`] with [`from_rel_term`].
/// Source-position errors from the term parser surface as
/// [`ReleaseError::SourceParse`]; structural errors from the .rel-shape
/// validation surface as the existing `Rel*` variants without source
/// positions.
///
/// # Examples
///
/// ```
/// let src = br#"{release, {"myapp", "1.0"}, {erts, "14.0"},
///  [{kernel, "9.0"}, {stdlib, "5.0"}]}."#;
/// let spec = erly_release::from_rel_source_bytes(src).unwrap();
/// assert_eq!(spec.name, "myapp");
/// assert_eq!(spec.vsn, "1.0");
/// assert_eq!(spec.erts_vsn, "14.0");
/// assert_eq!(spec.applications.len(), 2);
/// ```
pub fn from_rel_source_bytes(bytes: &[u8]) -> Result<RelSpec, ReleaseError> {
    let term =
        erly_erl_term::parse_term(bytes).map_err(|e| ReleaseError::SourceParse { source: e })?;
    from_rel_term(&term)
}

// Re-exports from sister crates for consumers walking BEAMs or dealing with
// start types without needing to add those crates as direct dependencies.

/// Re-exported from `erly_appup`. The start type of an application as listed
/// in the `.rel` file and materialised by [`from_rel_term`].
pub use erly_appup::ApplicationStartType;

/// Re-exported from `erly_beam_format`. Consumers that want to parse the raw
/// `.beam` bytes exposed by [`ApplicationDir::beams`] into a typed value call
/// `ParsedBeam::from_bytes` on each slice.
pub use erly_beam_format::ParsedBeam;

/// Re-exported from `erly_beam_format`. Error type for [`ParsedBeam`]
/// parsing.
pub use erly_beam_format::BeamError;

// Re-exports for the typed accessors on `Release` / `ApplicationDir`, so
// consumers pattern-matching the returned values can name the types without
// adding the sibling parser crates as direct dependencies.

/// Re-exported from `erly_boot_script`. Returned by [`Release::boot`] and
/// [`Release::script`].
pub use erly_boot_script::BootScript;

/// Re-exported from `erly_relup`. Returned by [`Release::relup`].
pub use erly_relup::Relup;

/// Re-exported from `erly_app_resource`. Returned by [`ApplicationDir::app`].
pub use erly_app_resource::App;
