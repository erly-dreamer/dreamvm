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
//! use erly_project::detect;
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
//! locations so a consumer does not need to know each tool's quirks.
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
//! # Related crates
//!
//! - `erly-project-probe` - resolves dependencies by invoking the build
//!   tool, for cases this crate's heuristic scan cannot handle (macros,
//!   dynamic config).
//! - `erly-project-lock` - reads resolved dependency trees from lock
//!   files.
//!
//! # Runtime stance and limitations
//!
//! Filesystem reads only; no subprocess invocation, no async, no logging.
//! The crate works on machines without `mix`, `rebar3`, or `gleam`
//! installed.
//!
//! Detection is heuristic: build configuration files are read as text and
//! scanned for known shapes. Config that computes values dynamically (a
//! `mix.exs` that calls functions to build its `deps/0` list, a
//! `rebar.config` that uses macros) is not evaluated. Consumers that need
//! exact resolution of such configs should use `erly-project-probe`.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::panic)]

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
