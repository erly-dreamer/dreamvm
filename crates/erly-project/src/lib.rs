//! `erly-project` — Mix / rebar3 / Gleam project layout discovery.
//!
//! Given a project root directory, detect whether it is a Mix, rebar3, or
//! Gleam project and return a typed [`Project`] value enumerating its apps,
//! declared dependencies, source roots, and BEAM output directories.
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
//! # Entry points
//!
//! - [`detect`] — tries gleam.toml, mix.exs, rebar.config in order.
//! - [`detect_mix`] — Mix only.
//! - [`detect_rebar3`] — rebar3 only.
//! - [`detect_gleam`] — Gleam only.
//!
//! All return `Ok(None)` when the corresponding marker file is absent,
//! `Ok(Some(project))` on success, and `Err(_)` when a marker is present
//! but cannot be read or parsed.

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
