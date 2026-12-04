//! Public data types for the dependency probe.
//!
//! All types are plain data (`Send + Sync + 'static`) with no I/O.

use std::path::PathBuf;

/// The resolved dependency tree returned by each build-tool wrapper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepTree {
    /// The project's own apps, one tree per app, in the order the tool
    /// prints them.
    ///
    /// A single-app project has one root. A rebar3 project with several
    /// apps (`apps/*`) prints one root row per app, and the dependencies
    /// that rebar3 attributes to the project follow the last of them. A
    /// rebar3 project with no app of its own (only dependencies, such as
    /// `_checkouts` apps) prints just its dependency rows, and each of those
    /// becomes a root. A Mix umbrella prints one `==> app` section per child
    /// app, and each section becomes a root. Gleam always reports one root.
    pub roots: Vec<DepNode>,
}

/// A single node in the dependency tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepNode {
    pub name: String,
    pub version: VersionSpec,
    pub source: SourceTag,
    /// Whether Mix marked this dep as an override (`*override*` suffix).
    ///
    /// Mix appends ` *override*` after the source-tag paren when a dep's
    /// version is forced via `override: true` in `mix.exs`. Only Mix sets
    /// this; rebar3 and Gleam always leave it `false`.
    pub is_override: bool,
    pub children: Vec<DepNode>,
}

/// What kind of version string the tool reported.
///
/// Mix `deps.tree` reports the *requirement* declared in `mix.exs` (e.g.
/// `~> 1.4`), not the resolved/pinned version. The locked version requires
/// reading `mix.lock` (see [`crate::project_lock`]). rebar3 and
/// gleam report the resolved pinned version. The Mix root line and Mix
/// path-deps emit no version at all; those cases use `None`. Callers
/// must handle all three shapes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionSpec {
    /// The tool emitted no version for this node. Mix's root line and
    /// path-dep lines that omit a version specifier land here.
    None,
    /// A version requirement spec (Mix only): `~> 1.4`, `>= 1.0 and < 2.0`,
    /// etc.
    Requirement(String),
    /// A resolved pinned version: `1.4.2`, `2.12.0`, etc.
    Pinned(String),
}

/// What the build tool said about where the dep came from.
///
/// `Unknown` is the fallback after the per-tool classifiers have run: a
/// source tag no heuristic claims (a future tool release's new source
/// kind) lands there rather than as a parse error, so callers do not
/// break when the tool adds a new source kind. The payload is the tag
/// text extracted from the tool's row after the parser's preprocessing
/// (ANSI stripping and Latin-1 `\x{NNNN}` escape decoding), not raw
/// tool output. Tags the heuristics do claim never reach it: Mix folds
/// a slash- or dot-containing tag into [`SourceTag::Path`] and a
/// recognized SCM-scheme URL into [`SourceTag::Git`]. A URI-shaped tag
/// whose scheme is outside the recognized SCM set lands here: Mix's
/// Git and Path producers can print the identical label, so the tree
/// output alone does not establish provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceTag {
    /// Hex package (default for Mix and rebar3 hex deps).
    Hex,
    /// Git dep. `url` is populated when the tool emits it: Mix git deps carry
    /// both url and ref (`ref_`), while `rebar3 tree --verbose` carries the url
    /// only. rebar3's verbose output (`rebar_prv_deps_tree:type/2`) prints the
    /// bare source URL for BOTH git and hg deps with no VCS-kind marker, so a
    /// verbose URL folds into this variant; `ref_` stays `None` because verbose
    /// output does not carry the ref.
    Git {
        url: Option<String>,
        ref_: Option<String>,
    },
    /// Local path dep.
    Path(PathBuf),
    /// Mercurial dep. Populated only from rebar3's non-verbose `hg repo` marker
    /// (`rebar3 tree --verbose` prints a bare URL indistinguishable from a git
    /// dep, which lands in `Git`). Distinct from `Git` because some downstream
    /// callers will dispatch differently on VCS kind.
    Hg {
        url: Option<String>,
        ref_: Option<String>,
    },
    /// rebar3 `_checkouts` dep.
    CheckoutApp,
    /// The project app itself. rebar3 emits `(project app)` explicitly;
    /// Mix's root line emits no source tag and the parser synthesises this
    /// to keep the root-node shape uniform across tools.
    ProjectApp,
    /// The tool's output names no source for this dependency. `gleam deps
    /// tree` prints only `name vX.Y.Z`, although Gleam dependencies can come
    /// from Hex, git, or a local path; `manifest.toml` records which.
    Unreported,
    /// The tag text extracted from the tool's row after preprocessing
    /// (ANSI stripping and Latin-1 `\x{NNNN}` escape decoding), for a
    /// source tag the classifiers do not recognize (e.g. a future Mix
    /// `"hex package, override"`).
    Unknown(String),
}

/// Flat resolved-package entry for `gleam deps list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDep {
    pub name: String,
    pub version: String,
}

/// Which build tool a subprocess wrapper targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    Mix,
    Rebar3,
    Gleam,
}

impl std::fmt::Display for ToolKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ToolKind::Mix => write!(f, "mix"),
            ToolKind::Rebar3 => write!(f, "rebar3"),
            ToolKind::Gleam => write!(f, "gleam"),
        }
    }
}
