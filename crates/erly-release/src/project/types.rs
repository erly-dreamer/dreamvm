//! Public data types for project detection.
//!
//! All types are plain data (`Send + Sync + 'static`). No live handles,
//! no async, no salsa. Callers read these values and drive their own I/O.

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
/// We surface *declared* shape (what the manifest says), not *resolved*
/// shape (what a build / fetch produced). Tool builders that want resolved
/// versions read the lock file (`project_lock`) or shell out to the
/// build tool (`project_probe`); detection reports what is written in
/// `mix.exs`, `rebar.config`, or `gleam.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dep {
    /// Dependency name as declared (the Mix/Erlang atom name, or the Gleam
    /// `[dependencies]` key), e.g. `phoenix`, `cowboy`, `gleam_stdlib`.
    pub name: String,
    /// The declared version *requirement*, verbatim, when one is present.
    ///
    /// Mix: the requirement string in `{:dep, "~> 1.0"}` -> `~> 1.0`.
    /// rebar3: the version string in `{cowboy, "2.9.0"}` -> `2.9.0`.
    /// Gleam: the requirement in `foo = ">= 1.0.0 and < 2.0.0"` (or the
    /// `version = "..."` field of an inline-table dep).
    ///
    /// `None` when the declaration carries no requirement: bare-atom deps
    /// (`:ranch`, `{deps, [cowboy]}`) and path or VCS deps declared without
    /// one. A Mix git or path dep keeps its requirement
    /// (`{:dep, "~> 1.0", git: "..."}`), which Mix checks against the
    /// fetched version.
    pub requirement: Option<String>,
    /// Where the dependency comes from (registry, git, local path, ...).
    pub source: DepSource,
    /// Resolved location on disk, if the dep has been fetched/built.
    ///
    /// Detection reports declared shape, not resolved shape, so `root` is
    /// always `None` on values returned by [`super::detect`]. The field is
    /// retained because callers that resolve (driving a build, reading
    /// `deps/` or `_build/.../lib/`) populate it on the values they hand
    /// onward, and a uniform `Dep` shape across declared and resolved use
    /// avoids a parallel type.
    pub root: Option<PathBuf>,
}

/// Where a declared dependency comes from.
///
/// Mirrors the source-kind vocabulary used by the sibling
/// `project_probe` (`SourceTag`) and `project_lock` (`PackageSource`)
/// modules, narrowed to what a static scan of the manifest
/// can determine without resolving. The `Unknown` variant catches source
/// kinds detection does not model in detail, so a source a build tool adds
/// in a future release surfaces here rather than causing a detection error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DepSource {
    /// A registry package: Hex (Mix / rebar3) or the Gleam package index.
    ///
    /// The default when a dep is declared with only a version requirement
    /// (`{:phoenix, "~> 1.7"}`, `{cowboy, "2.9.0"}`,
    /// `gleam_stdlib = ">= 0.34.0"`) or as a bare atom (`{deps, [cowboy]}`).
    /// A rebar3 dependency declared under a hex alias
    /// (`{dep, {pkg, hex_name}, "1.0"}`) is `Registry` too; the hex package
    /// name is not recorded.
    Registry,
    /// A git-sourced dependency.
    ///
    /// `reference` is the pinned ref (tag / branch / commit / shorthand)
    /// when the manifest declares one, else `None` (the build tool then
    /// resolves the default branch). A rebar3 `git_subdir` dependency is
    /// reported by its repository URL and ref; the subdirectory is not
    /// part of this declared view.
    Git {
        /// Clone URL. For the Mix `github: "owner/repo"` shorthand this is
        /// the `owner/repo` slug verbatim, not an expanded `https://...`
        /// URL: the declared form is reported verbatim, not rewritten.
        url: String,
        reference: Option<String>,
    },
    /// A Mercurial-sourced dependency (rebar3 `hg`).
    Hg {
        url: String,
        reference: Option<String>,
    },
    /// A local path dependency
    /// (Mix `path: "../foo"`, rebar3 `{dep, {path, "..."}}`,
    /// Gleam `foo = { path = "../foo" }`).
    Path(PathBuf),
    /// A source kind whose declaration shape is recognised but not modelled
    /// in detail. The string is the source-kind tag as it appeared in the
    /// manifest: an unrecognised rebar3 source tag, or a Mix source option
    /// (`git`, `github`, `path`) whose value is not a string literal. For a
    /// Gleam inline table with no string `version`, `path`, or `git`, it is
    /// one key from that table, empty for an empty table.
    /// A rebar3 `git`, `git_subdir`, `hg` or `path` source tuple without a
    /// string URL or path is `Unknown` with that tag.
    /// A Mix Git dependency that names more than one of `branch:`, `ref:`
    /// and `tag:`, or one whose value is not a string literal, is also
    /// `Unknown` with its source option key: Mix rejects it.
    Unknown(String),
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
/// been built there yet. Callers that watch for new build artefacts
/// need a target path before the first build runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeamDir {
    pub path: PathBuf,
    pub app: String,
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
/// Obtained via [`super::detect`], [`super::detect_mix`],
/// [`super::detect_rebar3`], or [`super::detect_gleam`].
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
    /// Direct dependencies declared in the build config. Extracted from
    /// the `deps:` project keyword in `mix.exs`, the `{deps, [...]}` term in
    /// `rebar.config`, and the `[dependencies]` / `[dev-dependencies]`
    /// tables in `gleam.toml`. Empty when the project declares no
    /// dependencies.
    pub deps: Vec<Dep>,
    /// Directories containing source files.
    pub source_roots: Vec<SourceRoot>,
    /// Directories where compiled BEAM artefacts land (or will land).
    pub beam_dirs: Vec<BeamDir>,
    /// Gleam-specific type-cache artefact directories. Empty for non-Gleam
    /// projects.
    pub gleam_artefact_dirs: Vec<GleamArtefactDir>,
}
