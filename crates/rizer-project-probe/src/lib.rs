//! `rizer-project-probe`: subprocess adapter for authoritative BEAM dependency
//! trees.
//!
//! Shells out to `mix deps.tree`, `rebar3 tree`, and `gleam deps tree` /
//! `gleam deps list` to capture the dependency trees that the build tools
//! themselves resolve. Where `rizer-project` discovers project layout via
//! filesystem heuristics with no subprocess invocation, this crate requires
//! the relevant tool to be on `PATH`.
//!
//! # Quick start
//!
//! ```no_run
//! use std::path::Path;
//! use rizer_project_probe::{mix_deps_tree, rebar3_tree, gleam_deps_tree, gleam_deps_list};
//!
//! // Mix project
//! let tree = mix_deps_tree(Path::new("/path/to/my_mix_project")).unwrap();
//! println!("root: {}", tree.root.name);
//!
//! // rebar3 project
//! let tree = rebar3_tree(Path::new("/path/to/my_rebar3_project")).unwrap();
//!
//! // Gleam project
//! let tree = gleam_deps_tree(Path::new("/path/to/my_gleam_project")).unwrap();
//! let list = gleam_deps_list(Path::new("/path/to/my_gleam_project")).unwrap();
//! ```
//!
//! # Pure parsers
//!
//! Each wrapper has a corresponding pure parser that takes captured tool
//! output as a `&str`. Use these in tests or sandboxed environments without
//! a toolchain available.
//!
//! ```no_run
//! use rizer_project_probe::{parse_mix_deps_tree, parse_rebar3_tree};
//!
//! let text = r#"my_app
//! |-- jason ~> 1.4 (Hex package)
//! `-- plug ~> 1.16 (Hex package)
//! "#;
//! let tree = parse_mix_deps_tree(text).unwrap();
//! assert_eq!(tree.root.children.len(), 2);
//! ```

pub mod error;
pub mod types;

mod gleam;
mod latin1_escape;
mod mix;
mod probe;
mod rebar3;

// Public re-exports: types.
pub use types::{DepNode, DepTree, ResolvedDep, SourceTag, ToolKind, VersionSpec};

// Public re-exports: error types.
pub use error::{ParseError, ProbeError};

// Public re-exports: subprocess wrappers.
pub use gleam::{gleam_deps_list, gleam_deps_tree};
pub use mix::mix_deps_tree;
pub use probe::probe_deps;
pub use rebar3::rebar3_tree;

// Public re-exports: pure parsers.
pub use gleam::{parse_gleam_deps_list, parse_gleam_deps_tree};
pub use mix::parse_mix_deps_tree;
pub use rebar3::parse_rebar3_tree;
