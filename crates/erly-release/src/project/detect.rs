//! Combined `detect` entry point for project detection.
//!
//! Tries each per-tool detector in order: `gleam.toml -> mix.exs ->
//! rebar.config`. Gleam goes first because a Gleam package can sit inside
//! a Mix umbrella (Gleam generates `mix.exs` for Erlang interop); checking
//! Gleam first ensures we detect such projects as Gleam rather than Mix.
//!
//! The per-tool detectors are exported from the `project` module (behind
//! `feature = "project"`) so callers that need explicit ordering or
//! multi-loader composition have access to them.

use std::path::Path;

use super::error::ProjectError;
use super::gleam::detect_gleam;
use super::mix::detect_mix;
use super::rebar3::detect_rebar3;
use super::types::Project;

/// Unified project detection entry point.
///
/// Tries `gleam.toml`, then `mix.exs`, then `rebar.config`. Returns the
/// first match.
///
/// - `Ok(Some(project))` — a recognised project was found and parsed.
/// - `Ok(None)` — no recognised marker file at `root`.
/// - `Err(_)` — a recognised marker file exists but reading or parsing
///   failed.
pub fn detect(root: &Path) -> Result<Option<Project>, ProjectError> {
    if let Some(project) = detect_gleam(root)? {
        return Ok(Some(project));
    }
    if let Some(project) = detect_mix(root)? {
        return Ok(Some(project));
    }
    if let Some(project) = detect_rebar3(root)? {
        return Ok(Some(project));
    }
    Ok(None)
}
