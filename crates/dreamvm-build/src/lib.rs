#![forbid(unsafe_code)]

//! Compile Erlang, Elixir, or Gleam code when Cargo builds your Rust executable.
//! Cargo runs a build script (`build.rs`) before compiling your crate. The script
//! can build individual Erlang modules or hand a project to Rebar3, Mix, or Gleam,
//! then bundle the compiled application in a ZIP file for embedding.
//!
//! # Quick start
//!
//! Add the helper to your build script's dependencies in `Cargo.toml`.
//!
//! ```toml
//! [build-dependencies]
//! dreamvm-build = "0.1"
//! ```
//!
//! With the Erlang compiler available on the build machine, save this module
//! as `beam/greeting.erl`. In Erlang, `hello/0` names a function with no arguments.
//!
//! ```erlang
//! -module(greeting).
//! -export([hello/0]).
//! hello() -> <<"hello">>.
//! ```
//!
//! Place this `build.rs` beside `Cargo.toml`, then run `cargo build`.
//!
//! ```no_run
//! use dreamvm_build::ErlangApp;
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     ErlangApp::new("greetings", "1.0.0")
//!         .source("beam/greeting.erl")
//!         .pack_to_out_dir("greetings.zip")?;
//!     Ok(())
//! }
//! ```
//!
//! The archive holds the compiled `greeting` module and its application
//! descriptor. In your Rust application,
//! `include_bytes!(concat!(env!("OUT_DIR"), "/greetings.zip"))` embeds those
//! bytes in the executable. Editing the Erlang source tells Cargo to rebuild it.
//!
//! # Packaging an application
//!
//! - Use [`RebarApp`], [`MixApp`], or [`GleamApp`] when the project already has
//!   a `rebar.config`, `mix.exs`, or Erlang-target `gleam.toml`, respectively.
//! - Use [`pack_application`] for an existing compiled application. It packages
//!   the `ebin/` directory and optional `priv/` application data. Native libraries
//!   and executable resources need to be deployed separately.
//! - If the builder can't find your compiler, [`toolchain`] documents how each
//!   tool is located, including the `DREAMVM_OTP_ROOT` override for Erlang.
//!
//! # Feature flags
//!
//! The builders and archive helpers work with the default features.
//! `cli-assembly` enables the assembly pipeline used by the DREAM CLI.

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
