//! Static call-graph builder over rizer-core-erlang `Module` values.
//!
//! Build a queryable call graph from one or more typed Core Erlang modules.
//! Edges are classified as static-local, static-remote, or dynamic;
//! consumers query reachability, run Tarjan SCC decomposition, and
//! enumerate calls whose target module was not provided in the program
//! input.
//!
//! See `docs/crates/rizer-callgraph.md` for scope, classification rules,
//! and the design rationale (three call kinds, static-only edges with
//! dynamic-as-counter, oracle inheritance per ADR 0010).
//!
//! Layer 5 per ADR 0001. Sans-io per ADR 0002. No `unsafe`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod build;
mod graph;
mod scc;

pub use build::{BuildError, build, build_program};
pub use graph::{ModuleCallGraph, ProgramCallGraph};
