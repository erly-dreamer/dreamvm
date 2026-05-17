//! Public data types for `rizer-project`.
//!
//! All types are plain data (`Send + Sync + 'static`). No live handles,
//! no async, no salsa. Consumers read these values and drive their own I/O.

use std::path::PathBuf;

/// Which build tool manages the project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuildTool {
    Mix,
    Rebar3,
    Gleam,
}

/// One application within a project.
///
/// Single-app projects have exactly one. Umbrella Mix projects, multi-app
/// rebar3 projects, and Gleam mono-package projects each have one entry
/// per app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    pub name: String,
    /// Filesystem root of this app (e.g. `apps/my_app` for umbrellas,
    /// or the project root for single-app projects).
    pub root: PathBuf,
}

/// A direct dependency declared in the project's build config.
///
/// `root` is `None` when the dep is declared but not yet fetched/built.
/// Tool builders that want to ensure a project is built drive that
/// themselves; we surface declared shape, not resolved shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dep {
    pub name: String,
    /// Resolved location on disk, if the dep has been fetched/built.
    pub root: Option<PathBuf>,
}

/// A directory containing source files (`lib/`, `src/`, `apps/*/lib/`, ...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRoot {
    pub path: PathBuf,
    /// Which app this source root belongs to. `None` for project-wide
    /// roots that do not map to a single app.
    pub app: Option<String>,
}

/// A directory containing compiled BEAM artefacts.
///
/// The crate constructs each `BeamDir` from the app name without
/// verifying disk state, so the path is reported even when nothing has
/// been built there yet. Consumers that watch for new build artefacts
/// need a target path before the first build runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeamDir {
    pub path: PathBuf,
    pub app: Option<String>,
}

/// A Gleam-specific artefact cache directory
/// (`build/<env>/erlang/<pkg>/_gleam_artefacts`).
///
/// Empty for Mix and rebar3 projects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GleamArtefactDir {
    pub path: PathBuf,
    pub app: Option<String>,
}

/// Typed description of a BEAM project's layout on disk.
///
/// Obtained via [`crate::detect`], [`crate::detect_mix`],
/// [`crate::detect_rebar3`], or [`crate::detect_gleam`].
///
/// All paths are absolute when `detect` is called with an absolute root;
/// relative otherwise. Callers should normalise to absolute before
/// persisting or watching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    /// Project name. Extracted from the build config or falls back to the
    /// directory name.
    pub name: String,
    /// Absolute path to the project root.
    pub root: PathBuf,
    /// Which build tool this project uses.
    pub build_tool: BuildTool,
    /// Apps within the project.
    pub apps: Vec<App>,
    /// Direct dependencies declared in the build config. v0.1 does not
    /// parse dependency declarations from Mix/rebar3/Gleam configs; this
    /// field is empty at v0.1 and reserved for a future release.
    pub deps: Vec<Dep>,
    /// Directories containing source files.
    pub source_roots: Vec<SourceRoot>,
    /// Directories where compiled BEAM artefacts land (or will land).
    pub beam_dirs: Vec<BeamDir>,
    /// Gleam-specific type-cache artefact directories. Empty for non-Gleam
    /// projects.
    pub gleam_artefact_dirs: Vec<GleamArtefactDir>,
}
