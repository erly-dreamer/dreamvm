//! Convenience dispatcher: `probe_deps` over a `Project` value.

use crate::project::{BuildTool, Project};

use super::error::ProbeError;
use super::types::DepTree;

/// Probe the dependency tree for `project`, dispatching to the appropriate
/// per-tool wrapper based on `project.build_tool`.
///
/// Returns the `DepTree` from the relevant tool, or a `ProbeError` if the
/// tool cannot be spawned, exits non-zero, or produces unparseable output.
///
/// Note on rebar3: if the project root has no rebar.lock yet, rebar3 will
/// attempt to fetch and lock dependencies during this call. That behaviour
/// is rebar3's normal operation; this crate does not suppress it.
pub fn probe_deps(project: &Project) -> Result<DepTree, ProbeError> {
    match project.build_tool {
        BuildTool::Mix => super::mix::mix_deps_tree(&project.root),
        BuildTool::Rebar3 => super::rebar3::rebar3_tree(&project.root),
        BuildTool::Gleam => super::gleam::gleam_deps_tree(&project.root),
    }
}
