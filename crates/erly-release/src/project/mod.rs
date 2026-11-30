//! Detect Mix, rebar3, and Gleam project layouts from disk.
//!
//! Given a project root directory, [`detect`] reads its build configuration
//! and returns a typed [`Project`] enumerating apps, declared dependencies,
//! source roots, and BEAM output directories. Use this crate when you are
//! building a Rust tool that needs to walk a BEAM project's source tree,
//! locate its compiled beams, or enumerate its declared dependencies
//! without reimplementing the conventions of each build tool.
//!
//! # Quick start
//!
//! ```rust,no_run
//! use std::path::Path;
//! use erly_release::project::detect;
//!
//! let root = Path::new("/path/to/my_project");
//! match detect(root).unwrap() {
//!     Some(project) => println!("{:?} uses {:?}", project.name, project.build_tool),
//!     None => println!("no recognised project at {}", root.display()),
//! }
//! ```
//!
//! # Background
//!
//! BEAM projects come in three common build-tool flavours:
//!
//! - **Mix** is the Elixir build tool. Its marker is a `mix.exs` at the
//!   project root.
//! - **rebar3** is the most-used Erlang build tool. Its marker is a
//!   `rebar.config`.
//! - **Gleam** is a newer language that compiles to Erlang. Its marker is
//!   a `gleam.toml`.
//!
//! Each tool lays out source directories and build artefacts differently.
//! This crate reads the marker files and reports the conventional
//! locations so a caller does not need to know each tool's quirks.
//!
//! # Entry points
//!
//! - [`detect`] - tries `gleam.toml`, then `mix.exs`, then `rebar.config`,
//!   returning the first match.
//! - [`detect_gleam`] / [`detect_mix`] / [`detect_rebar3`] - the per-tool
//!   detectors, for callers that want explicit ordering.
//!
//! All return `Ok(None)` when the corresponding marker file is absent,
//! `Ok(Some(project))` on success, and `Err(_)` when a marker is present
//! but cannot be read or parsed.
//!
//! # Related modules
//!
//! - [`crate::project_probe`] - resolves dependencies by invoking the build
//!   tool, for cases this module's heuristic scan cannot handle (macros,
//!   dynamic config).
//! - [`crate::project_lock`] - reads locked dependency sets from lock
//!   files.
//!
//! # Runtime stance and limitations
//!
//! Filesystem reads only; no subprocess invocation, no async, no logging.
//! Detection works on machines without `mix`, `rebar3`, or `gleam`
//! installed.
//!
//! Detection reads build configuration without running it. `rebar.config`
//! and `.app.src` files are Erlang terms and are read as rebar3 reads them;
//! `mix.exs` is Elixir code, scanned as text for known shapes. Config that
//! computes values dynamically (a `mix.exs` whose `project/0` or `deps`
//! list is built by function calls, a `rebar.config.script`) is not
//! evaluated; [`detect_mix`] documents exactly which `mix.exs` forms it
//! reads. Callers that need
//! exact resolution of such configs should use [`crate::project_probe`].

mod detect;
mod error;
mod gleam;
mod mix;
mod rebar3;
mod types;

// Public surface.
pub use detect::detect;
pub use error::ProjectError;
pub use gleam::detect_gleam;
pub use mix::detect_mix;
pub use rebar3::detect_rebar3;
pub use types::{App, BeamDir, BuildTool, Dep, DepSource, GleamArtefactDir, Project, SourceRoot};
