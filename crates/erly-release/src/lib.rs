//! Read the manifest of an OTP release to find out which Erlang runtime and
//! application versions it ships. A release bundles applications that run
//! together, such as a service built with Mix or Rebar3. You can inspect its
//! `.rel` manifest from Rust before unpacking or starting the service.
//!
//! # Quick start
//!
//! ```toml
//! [dependencies]
//! erly-release = "0.1"
//! ```
//!
//! Read a `.rel` file's contents as Erlang source text.
//!
//! ```rust
//! use erly_release::{ApplicationStartType, from_rel_source_bytes};
//!
//! let manifest = br#"{release, {"orders", "1.0"}, {erts, "14.0"},
//!     [{kernel, "9.0"}, {stdlib, "5.0"}]}."#;
//! let release = from_rel_source_bytes(manifest)?;
//! assert_eq!(release.erts_vsn, "14.0");
//! let kernel = &release.applications[0];
//! assert_eq!(kernel.name.as_str(), "kernel");
//! assert_eq!(kernel.vsn, "9.0");
//! assert_eq!(kernel.start_type, ApplicationStartType::Permanent);
//! # Ok::<(), erly_release::ReleaseError>(())
//! ```
//!
//! The manifest pins version `9.0` of the `kernel` application. Its entry
//! omits the start type, so the parsed value carries OTP's default of
//! `permanent`.
//!
//! # Release files
//!
//! - [`RelSpec`] holds the parsed manifest. Use [`from_rel_term`] if you
//!   already have a decoded Erlang term.
//! - [`app_resource`] reads an application's `.app` descriptor. [`boot_script`]
//!   reads startup instructions, and [`relup`] reads release upgrade steps.
//! - [`parse_releases`] reads the installed `RELEASES` registry from bytes.
//!   Use [`write_releases_atomic`] to replace that registry on disk.
//!
//! # Feature flags
//!
//! Manifest, configuration, and registry parsing work with the default features.
//!
//! - `tarball` adds archive inspection. Pass the result of `decompress_if_gzip`
//!   to `from_tarball_bytes` and keep that buffer alive while inspecting the
//!   [`Release`]. Its entries describe what the archive actually contains.
//! - `project` adds discovery of Mix, Rebar3, and Gleam projects and their
//!   lockfiles.
//! - `serde` enables Serde support on the shared symbol, term, and BEAM
//!   dependencies.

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
