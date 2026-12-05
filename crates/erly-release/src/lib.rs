//! Walk OTP release tarballs, parse `.rel` files, and read or write the
//! `$ROOT/releases/RELEASES` registry.
//!
//! The `from_tarball_bytes` function (behind `feature = "tarball"`) takes the
//! decompressed tar bytes of a release tarball (a `.tar.gz` produced by
//! `systools:make_tar/2,3`, by rebar3's release task, or by Mix release,
//! passed through `decompress_if_gzip`) and returns a typed [`Release`]
//! enumerating the applications it contains, their per-application BEAM
//! modules, the parsed release resource (`.rel`) file, and raw byte slices
//! into the tarball for the boot script (`.script` / `.boot`), the upgrade
//! script (`relup`), and the runtime config (`sys.config`, `vm.args`).
//!
//! ## Quick start
//!
//! Parse a `.rel` source term directly (no tarball needed):
//!
//! ```
//! let src = br#"{release, {"myapp", "1.0"}, {erts, "14.0"},
//!  [{kernel, "9.0"}, {stdlib, "5.0"}]}."#;
//! let spec = erly_release::from_rel_source_bytes(src).unwrap();
//!
//! assert_eq!(spec.name, "myapp");
//! assert_eq!(spec.erts_vsn, "14.0");
//! assert_eq!(spec.applications.len(), 2);
//! ```
//!
//! Walk a full tarball (requires `feature = "tarball"`) by decompressing first,
//! then handing the already-decompressed bytes to the walker:
//!
//! ```no_run
//! # #[cfg(feature = "tarball")]
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let raw_tarball_bytes = std::fs::read("myapp-1.0.tar.gz")?;
//! let decompressed = erly_release::decompress_if_gzip(&raw_tarball_bytes)?;
//! let release = erly_release::from_tarball_bytes(&decompressed)?;
//! // `release` borrows from `decompressed`; keep both alive.
//! # Ok(())
//! # }
//! # #[cfg(not(feature = "tarball"))]
//! # fn main() {}
//! ```
//!
//! ## Background
//!
//! An OTP *release* bundles one ERTS version with a pinned set of
//! applications, laid out on disk under a fixed structure
//! (`lib/<App>-<Vsn>/`, `releases/<RelVsn>/`). `systools:make_tar/2,3`
//! packs that tree into a tarball; the `release_handler` application
//! unpacks and upgrades releases at runtime and tracks their state in a
//! registry file at `$ROOT/releases/RELEASES`.
//!
//! If you are coming from Rust: the on-disk layout is documented under
//! `lib/sasl/doc/references/rel.md`. `.rel` and `RELEASES` are
//! `file:consult/1` source text (period-terminated Erlang terms), and
//! `.boot` is an ETF blob. This crate walks that layout and exposes typed
//! accessors so you do not have to parse the source text or classify tar
//! entries yourself.
//!
//! ## Main entry points
//!
//! Tarball walker (requires `feature = "tarball"`):
//! - `from_tarball_bytes` - the primary entry. Takes
//!   **already-decompressed** tar bytes, walks every entry, and returns a
//!   typed [`Release`] borrowing the input slice. It does not
//!   auto-decompress; still-gzipped input is rejected with
//!   [`ReleaseError::GzipNotDecompressed`] (call `decompress_if_gzip`
//!   first).
//! - `decompress_if_gzip` - gzip auto-detect helper. Returns a
//!   `std::borrow::Cow` (borrowed for raw input, owned for gzip); the
//!   caller keeps the result alive and passes it to `from_tarball_bytes`.
//! - [`Release`] / [`ApplicationDir`] - the typed walk result. Raw byte
//!   slices for `.boot`, `relup`, `sys.config`, and `vm.args` are exposed
//!   directly; typed accessors ([`Release::boot`], [`Release::relup`],
//!   [`ApplicationDir::app`]) parse them on demand.
//!
//! `.rel` parsing:
//! - [`from_rel_source_bytes`] - parse `.rel` source text directly into a
//!   typed [`RelSpec`]; its string fields must be charlists, as OTP
//!   requires of a `.rel` file.
//! - [`from_rel_term`] - parse a predecoded [`erly_etf::Term`] instead,
//!   for tools that already hold the decoded term; it accepts binary
//!   string fields as a host-side normalization.
//!
//! `RELEASES` registry:
//! - [`parse_releases`] / [`from_releases_term`] / [`releases_to_term`] /
//!   [`print_releases`] - sans-io core over [`ReleaseEntry`].
//! - [`read_releases`] / [`write_releases`] / [`write_releases_atomic`] /
//!   [`ensure_releases`] - filesystem access. Atomic writes stage the
//!   complete registry in the destination directory before replacing it.
//!
//! ## Related modules and crates
//!
//! - [`erly_etf`] - external term format; the [`erly_etf::Term`] that
//!   [`from_rel_term`] and [`from_releases_term`] accept.
//! - [`erly_beam`] - parse the raw `.beam` bytes exposed by
//!   [`ApplicationDir::beams`] via `ParsedBeam::parse`.
//! - [`boot_script`] - parse the `.boot` / `.script` bytes surfaced by
//!   [`Release::boot`] / [`Release::script`].
//! - [`relup`] - parse the `relup` bytes surfaced by [`Release::relup`].
//! - [`app_resource`] - parse the `.app` bytes surfaced by
//!   [`ApplicationDir::app`].
//! - [`appup`] - [`ApplicationStartType`], re-exported below.
//! - [`erly_symbols`] - identity types ([`erly_symbols::Atom`]) used as map
//!   keys.
//!
//! ## Runtime stance and limitations
//!
//! `from_tarball_bytes` and the `RELEASES` sans-io core are
//! runtime-neutral: they take bytes in and give typed values out, owning no
//! I/O. The four `RELEASES` filesystem functions are thin synchronous
//! `std::fs` wrappers over that core. No async runtime, no threads, no
//! logging. No `unsafe`, no panics on user input.
//!
//! [`Release<'a>`] borrows byte slices from the decompressed tarball bytes;
//! those bytes must remain alive for as long as the `Release` (or any slice
//! derived from it) is in use. The crate reports the *shape* of a release,
//! not its *consistency*: it does not verify that every application in
//! `.rel` has a matching `lib/<App>-<Vsn>/` directory, or that any two
//! `.beam` files agree on module attributes. That analysis belongs to a
//! higher-layer validator.

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]

pub mod app_resource;
pub mod appup;
pub mod boot_script;
pub mod config;
#[cfg(feature = "project")]
#[allow(missing_docs)]
#[deny(clippy::unwrap_used, clippy::panic)]
pub mod project;
#[cfg(feature = "project")]
#[allow(missing_docs)]
pub mod project_lock;
#[cfg(feature = "project")]
#[allow(missing_docs)]
pub mod project_probe;
pub mod relup;

mod registry;
mod registry_io;
mod rel;
mod source_text;
mod types;
#[cfg(feature = "tarball")]
mod walk;

pub mod error;

pub use error::ReleaseError;

// Re-export the typed `#[source]` carried by
// `ReleaseError::{RelSourceDecode, SourceParse, ReleasesSourceDecode}` so
// callers can name it without taking a direct dependency on `erly-etf`'s
// `consult` module.
pub use erly_etf::consult::ParseError as ErlTermParseError;

pub use registry::{
    LibEntry, ReleaseEntry, ReleaseStatus, from_releases_term, parse_releases, print_releases,
    releases_to_term,
};
pub use registry_io::{ensure_releases, read_releases, write_releases, write_releases_atomic};
pub use rel::from_rel_term;
pub use types::{ApplicationDir, RelApplication, RelSpec, RelWarning, Release};
#[cfg(feature = "tarball")]
pub use walk::{decompress_if_gzip, decompress_if_gzip_limited, from_tarball_bytes};

/// Parse `.rel` source bytes directly into a typed [`RelSpec`].
///
/// Composes [`erly_etf::consult::parse_term`] with the `.rel` shape
/// parser in charlist-only mode: the string fields (release name and
/// version, ERTS version, application versions) must be charlists, and a
/// binary literal there is rejected with [`ReleaseError::RelMalformed`],
/// as `systools_make:string_p/1` rejects it. The predecoded-term entry
/// [`from_rel_term`] accepts binaries in those fields as a host-side
/// normalization.
///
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
    let term = erly_etf::consult::parse_term(bytes)
        .map_err(|e| ReleaseError::SourceParse { source: e })?;
    crate::rel::from_rel_source_term(&term)
}

// Re-exports from absorbed modules and sister crates for callers walking BEAMs
// or dealing with start types without needing extra path qualifiers.

/// The start type of an application as listed in the `.rel` file and
/// materialised by [`from_rel_term`].
pub use appup::ApplicationStartType;

/// Re-exported from `erly_beam`. Callers that want to parse the raw
/// `.beam` bytes exposed by [`ApplicationDir::beams`] into a typed value call
/// `ParsedBeam::parse` on each slice.
pub use erly_beam::ParsedBeam;

/// Re-exported from `erly_beam`. Error type for [`ParsedBeam`] parsing.
pub use erly_beam::BeamError;

/// Returned by [`Release::boot`] and [`Release::script`].
pub use boot_script::BootScript;

/// Returned by [`Release::relup`].
pub use relup::Relup;

/// Returned by [`ApplicationDir::app`].
pub use app_resource::App;

/// Returned by [`Release::sys_config`].
pub use config::SysConfig;

/// Returned by [`Release::vm_args`].
pub use config::VmArgs;

pub use app_resource::AppResourceError;
pub use boot_script::BootScriptError;
pub use config::{SysConfigError, VmArgsError};
pub use erly_etf::Term;
pub use erly_symbols::Atom;
pub use relup::RelupError;
