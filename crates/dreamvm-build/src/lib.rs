#![forbid(unsafe_code)]

//! Compile and package Erlang, Gleam, and Elixir Mix applications at `cargo build`
//! time for embedding in a Rust executable.
//!
//! Add `dreamvm-build` to `[build-dependencies]`, then invoke [`ErlangApp`],
//! [`RebarApp`], [`GleamApp`], or [`MixApp`] from `build.rs`. Each builder resolves the matching
//! BEAM toolchain via [`toolchain`], emits `cargo:rerun-if-changed` and
//! `cargo:rerun-if-env-changed` directives, compiles sources into an isolated
//! staging directory, and writes a deterministic ZIP archive into `OUT_DIR`
//! validated by `dreamvm-core-code`.
//!
//! # Quick start
//!
//! ```no_run
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     dreamvm_build::ErlangApp::new("my_app", "1.2.3")
//!         .sources(["beam/order_rules.erl"])
//!         .pack_to_out_dir("my_app.zip")?;
//!     Ok(())
//! }
//! ```
//!
//! Rebar3, Gleam, and Elixir Mix subprojects follow the same pattern via
//! [`RebarApp::new`], [`GleamApp::new`], and [`MixApp::new`].
//!
//! # Main entry points
//!
//! - [`ErlangApp`], [`RebarApp`], [`GleamApp`], and [`MixApp`] compile Erlang
//!   `.erl` sources, Rebar3 projects, Gleam Erlang-target projects, and Elixir
//!   Mix projects directly into `OUT_DIR` archives with automatic Cargo rebuild
//!   tracking.
//! - [`toolchain`] locates `erlc`, `elixirc`, `mix`, `gleam`, and `rebar3` across
//!   explicit `DREAMVM_*_ROOT` overrides, the pinned `dreamvm` tool cache, and
//!   sanctioned `PATH` discovery.
//! - [`pack_application`] and [`pack_application_with_options`] package an
//!   already-compiled OTP application directory (`ebin/<name>.app` and optional
//!   `priv/`) into deterministic [`ArchiveCompression::Deflated`] or
//!   [`ArchiveCompression::Stored`] archive bytes validated by
//!   `dreamvm-core-code`.
//! - [`AppBuildError`], [`PackApplicationError`], and
//!   [`ArchiveValidationError`] describe toolchain, compilation, packaging, and
//!   validation failures.
//!
//! # Related crates
//!
//! - `dreamvm-cli` implements `dreamvm build`, parsing `dreamvm.toml`,
//!   driving language compilers, and calling [`pack_application`] for each
//!   application.
//! - `dreamvm-core-code` validates embedded application archives at runtime
//!   through `EmbeddedApplication::from_zip_bytes` and `ApplicationBundle`.
//!
//! # Runtime stance
//!
//! Synchronous and build-time only. Returned bytes are deterministic when input
//! file contents are unchanged; host timestamps and permissions do not enter
//! the archive. Native libraries, object files, and executable `priv` resources
//! are rejected because an immutable archive cannot execute them on the target
//! host.

#[cfg(feature = "cli-assembly")]
#[doc(hidden)]
pub mod aot;
pub mod apps;
pub mod archive;
#[cfg(feature = "cli-assembly")]
#[doc(hidden)]
pub mod companion_stubs;
#[cfg(feature = "cli-assembly")]
#[doc(hidden)]
pub mod notices;
#[cfg(feature = "cli-assembly")]
#[doc(hidden)]
pub mod shake;
#[cfg(feature = "cli-assembly")]
#[doc(hidden)]
pub mod snapshot;
#[cfg(feature = "cli-assembly")]
#[doc(hidden)]
pub mod spec_check;
pub mod toolchain;

pub use apps::{AppBuildError, ErlangApp, GleamApp, MixApp, RebarApp};
pub use archive::*;

/// Compiles the Rust snippets in the application assembly reference.
///
/// The page becomes one item whose documentation is the page, so rustdoc runs
/// every `rust` block as a doctest. Filter it with
/// `cargo test -p dreamvm-build --doc doc_pages`.
#[cfg(doctest)]
mod doc_pages {
    #[doc = include_str!("../../../docs/reference/rust-sdk/assembly.md")]
    pub struct RefAssembly;
}
