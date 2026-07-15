# erly-project

Status: ready
Release: v0.1
Layer: 3 (no erly workspace deps; std + `toml` + `thiserror`)

## What this crate is

A reader for BEAM-target project layouts. Given a project root,
`erly-project` detects whether the directory is a Mix, rebar3,
or Gleam project and returns a typed `Project` value enumerating
its apps, declared dependencies, source roots, and BEAM output
directories.

Tool builders reach for this crate when they need:

- A "give me the project shape" entry point so they can walk
  source files, locate compiled BEAMs, or enumerate dependencies
  without re-implementing the (subtly different) conventions of
  Mix, rebar3, and Gleam.
- A common surface across the three build tools so callers can
  treat "the user's project" uniformly.
- A read-side discovery primitive: file watchers, LSP servers,
  static analyzers, deployment tools all need to know "where does
  the source live, where do the BEAMs land."

The crate's discovery is **filesystem-and-heuristics**, not
subprocess-driven: we read the build configuration files
(`mix.exs`, `rebar.config`, `gleam.toml`) and do a minimal
heuristic scan to extract the project's name, umbrella structure,
and dep declarations. We do **not** invoke `mix`, `rebar3`, or
`gleam` from this crate. The subprocess-driven dependency-tree
probe lives in `erly-project-probe` (which has shipped); this
crate ships heuristic detection because (a) the heuristics are
simple and predictable, (b) they work on machines without the
build tool installed (a frequent state on read-only analysis
runs and CI), and (c) the heuristic discovery captures everything
a tool builder typically needs without subprocess complexity.

The crate is **not** a build system. It does not compile, fetch
dependencies, or execute build steps. It surfaces shape; callers
do the work.

References:

- `https://hexdocs.pm/elixir/Mix.html`: Mix conventions.
- `https://rebar3.org/docs/`: rebar3 conventions.
- `https://gleam.run/writing-gleam/`: Gleam project structure.
- Prior-art Rust/BEAM analyser project loader:
  prior-art reference for the heuristic detection pipeline
  (port without the salsa pieces).

## Scope

A single crate exposing a typed `Project` value, per-tool
detection helpers, a unified `detect` entry point, and a typed
`ProjectError`.

### Input shape

```text
pub fn detect(root: &Path) -> Result<Option<Project>, ProjectError>;

pub fn detect_mix(root: &Path) -> Result<Option<Project>, ProjectError>;
pub fn detect_rebar3(root: &Path) -> Result<Option<Project>, ProjectError>;
pub fn detect_gleam(root: &Path) -> Result<Option<Project>, ProjectError>;
```

`detect` tries the three per-tool detectors in order:
`gleam.toml -> mix.exs -> rebar.config`. Gleam goes first because
`gleam.toml` is the authoritative project marker for a Gleam
project, and a Gleam package may sit inside a directory tree that
also contains a `mix.exs` (e.g. for downstream Elixir callers,
or as part of a larger workspace). Checking Gleam first ensures we
detect such trees as Gleam rather than Mix.

`Ok(None)` means no recognised marker file at the root.
`Ok(Some(project))` means a recognised project was found.
`Err(_)` means a recognised marker existed but reading or parsing
failed.

The per-tool detectors are exposed for callers that need explicit
ordering (e.g. multi-language workspaces).

### Output shape

```text
pub struct Project {
    pub name: String,
    pub root: PathBuf,
    pub build_tool: BuildTool,
    /// Apps within the project. Single-app projects have one;
    /// umbrellas / multi-app rebar3 / Gleam mono-package projects
    /// have one entry per app.
    pub apps: Vec<App>,
    /// Direct dependencies declared in the build config. Extracted
    /// from the `deps/0` function in `mix.exs`, the `{deps, [...]}`
    /// term in `rebar.config`, and the `[dependencies]` /
    /// `[dev-dependencies]` tables in `gleam.toml`. Empty when the
    /// project declares no dependencies.
    pub deps: Vec<Dep>,
    /// Directories containing source files.
    pub source_roots: Vec<SourceRoot>,
    /// Directories containing compiled BEAM artefacts. Reported
    /// even when not yet built (callers want a target to
    /// watch / probe).
    pub beam_dirs: Vec<BeamDir>,
    /// Gleam-specific cache artefact directories
    /// (`build/<env>/erlang/<pkg>/_gleam_artefacts`).
    /// Empty for Mix and rebar3 projects.
    pub gleam_artefact_dirs: Vec<GleamArtefactDir>,
}

pub enum BuildTool { Mix, Rebar3, Gleam }

pub struct App {
    pub name: String,
    pub root: PathBuf,
}

pub struct Dep {
    pub name: String,
    /// Declared version requirement, verbatim (`~> 1.0`, `2.9.0`,
    /// `>= 1.0.0 and < 2.0.0`). `None` for path / git / hg deps and
    /// bare-atom rebar3 deps.
    pub requirement: Option<String>,
    /// Where the dep comes from (registry / git / hg / path /
    /// unknown).
    pub source: DepSource,
    /// Resolved location on disk if the dep has been fetched/
    /// built. Always `None` here: this crate reports declared
    /// shape, not resolved shape. The field is retained so a
    /// caller that resolves can populate it on the same `Dep`
    /// type rather than introducing a parallel one.
    pub root: Option<PathBuf>,
}

pub enum DepSource {
    /// Hex (Mix / rebar3) or the Gleam package index. The default
    /// when a dep declares only a version requirement or is a bare
    /// atom.
    Registry,
    /// Git source. `url` is the declared form (the Mix
    /// `github: "owner/repo"` shorthand is reported verbatim, not
    /// expanded). `reference` is the pinned tag / branch / ref
    /// when declared, else `None`.
    Git { url: String, reference: Option<String> },
    /// Mercurial source (rebar3 `hg`).
    Hg { url: String, reference: Option<String> },
    /// Local path dep.
    Path(PathBuf),
    /// Forward-compat catch-all for a recognised-but-unmodelled
    /// source kind; the string is the source-tag verbatim.
    Unknown(String),
}

pub struct SourceRoot {
    pub path: PathBuf,
    /// Which app this source root belongs to. None for top-level
    /// source roots that don't map to a single app.
    pub app: Option<String>,
}

pub struct BeamDir {
    pub path: PathBuf,
    pub app: String,
}

pub struct GleamArtefactDir {
    pub path: PathBuf,
    pub app: Option<String>,
}
```

### Error type

```text
pub enum ProjectError {
    /// I/O error reading a project file or directory.
    Io { path: PathBuf, source: io::Error },
    /// `gleam.toml` was not valid TOML. No keys are required; a
    /// missing `name` falls back to the directory name.
    GleamConfigParse { detail: String },
    /// `mix.exs` heuristic scan could not find an `app:` key
    /// AND the directory name was non-UTF-8 (so we cannot fall
    /// back to it).
    MixAppNameUnknown { root: PathBuf },
    /// No `.app.src` was readable AND the directory name was
    /// non-UTF-8.
    Rebar3AppNameUnknown { root: PathBuf },
    /// `gleam.toml` has no `name` key AND the directory name is
    /// non-UTF-8 (so neither the config nor the filesystem
    /// fallback can supply a valid name).
    GleamAppNameUnknown { dir: PathBuf },
}
```

`ProjectError` implements `std::error::Error` and `Display`.

## Out of scope

### Out of domain

- **JavaScript-target Gleam build artefacts.** Gleam supports both
  Erlang and JavaScript targets; this crate enumerates Erlang-target
  artefacts under `build/<env>/erlang/<pkg>/` only. JavaScript-target
  build directories (`build/<env>/javascript/<pkg>/`) are out of domain
  for a BEAM toolbox. A caller needing JS-target discovery would
  belong in a separate JS-ecosystem tool, not in the BEAM-focused
  erly surface.

- **Subprocess invocation of `mix`, `rebar3`, or `gleam`.** This
  crate ships heuristic detection only. `erly-project-probe` has
  shipped for subprocess-driven dependency-tree capture (`mix
  deps.tree`, `rebar3 tree`, `gleam deps tree`); full config
  evaluation (evaluating `mix.exs` / `rebar.config` via the build
  tool) is not yet handled by any crate. Out-of-domain for this
  crate because the subprocess flavour involves I/O of a different
  shape (subprocess, environment variables) and belongs in a
  focused adapter.
- **Building / fetching deps.** Read-only enumeration; we do not
  invoke the build tool. Tool builders that want to ensure a
  project is built drive that themselves.
- **Cross-language linkage analysis.** Whether a Mix project
  declares Erlang deps that resolve to specific OTP libraries is
  a `erly-release`-level concern; this crate surfaces declared
  shape, not resolved shape.
- **Watching the project for changes.** File-system watch is
  caller-side; we expose paths to watch, not the watcher.
- **TypeSpec / Elixir-Spec / Gleam-type-cache reading.** Those
  live in their respective format crates (`erly-spec`,
  `erly-gleam-cache`). This crate enumerates *where* such
  artefacts live; callers read them via the format crates.

### Implemented: declared-dependency extraction

The `deps` vec is populated by parsing the build config. Supported
declaration shapes per ecosystem:

- **Mix (`mix.exs`).** The `deps/0` function body (block form
  `defp deps do ... end` / `def deps do ... end`, and the inline
  `defp deps, do: [...]` keyword form) is located by a
  keyword-balanced scan, and its literal list is parsed. Per
  entry:
  - Version requirement: `{:phoenix, "~> 1.7"}` ->
    `Registry` + `requirement`.
  - Requirement with options: `{:plug_cowboy, "~> 2.5", only: :prod}`.
    Option keys (`only:`, `runtime:`, `optional:`, `override:`,
    ...) are ignored; the requirement is read.
  - Path: `{:my_lib, path: "../my_lib"}` -> `Path`.
  - GitHub shorthand: `{:dep, github: "owner/repo"}` -> `Git` with
    the `owner/repo` slug as `url` (reported verbatim, not
    expanded to a URL).
  - Explicit git: `{:dep, git: "url", tag: "v1"}` (or `branch:` /
    `ref:`) -> `Git` with the ref.
  - Bare atom: `:ranch` -> `Registry`, no requirement.

  The `def deps` / `defp deps` function (the `mix new`-generated
  shape, referenced from `project/0` as `deps: deps()`) is the
  supported form. A `deps:` keyword inlined directly inside the
  `project/0` keyword list (`deps: [{:foo, "~> 1.0"}], ...`)
  rather than delegated to a function is a documented limitation
  (see *Deferred*); it is the less common form and adding a
  substring-keyed `deps:` scan inside `project/0` carries the
  same false-match surface the brace-depth-guarded app-name
  scanner already manages, without the function-boundary anchor.
- **rebar3 (`rebar.config`).** The `{deps, [...]}` term in the
  root config is parsed via a small Erlang-term tokenizer. Per
  entry: `{cowboy, "2.9.0"}` (pinned hex), bare atom `ranch`,
  `{dep, {git, "url", {tag, "1.0"}}}` / `{hg, ...}` /
  `{path, "../p"}`, and the verbose `{dep, {pkg, name}, "1.0"}`
  hex-alias form (treated as `Registry`).
- **Gleam (`gleam.toml`).** The `[dependencies]` and
  `[dev-dependencies]` tables are read via the `toml` crate. Per
  entry: a version-requirement string
  (`gleam_stdlib = ">= 0.34.0 and < 2.0.0"`), a registry
  inline-table (`foo = { version = ">= 1.0.0 and < 2.0.0" }`),
  a path inline-table (`foo = { path = "../foo" }`), or a git
  inline-table (`foo = { git = "url", ref = "v1.0" }`).
  Dev-dependencies are included in the enumeration; the `Dep`
  shape does not currently carry a dev/runtime flag (a `dev: bool`
  field is a candidate refinement if a caller needs the split).

### Deferred (with engineering reason)

- **Per-app deps in umbrella / multi-app projects.** Dependency
  extraction reads the **root** manifest only: the umbrella
  `mix.exs` `deps/0` and the root `rebar.config` `{deps, ...}`.
  Per-app deps declared in `apps/<app>/mix.exs` /
  `apps/<app>/rebar.config` are not merged into the project's
  `deps` vec.   Engineering reason: both Mix and rebar3 merge
  per-app deps with root deps at build time under non-obvious
  precedence (per-app overrides, profile interactions), and
  modelling that merge statically (which app a merged dep
  belongs to, how a root/app version conflict resolves) is
  its own design pass. The root deps are the common
  single-config case; the per-app merge has no committed
  fixtures and the merge semantics vary across build-tool
  versions.
- **Dynamically-constructed deps lists and inline `project/0`
  deps.** The Mix scan parses the literal list returned by a
  `def deps` / `defp deps` function. A list built with
  comprehensions, `if`/`case`, or `++` concatenation is not
  evaluated (we do not run Elixir); a `deps:` keyword inlined
  directly in the `project/0` keyword list (rather than
  delegated to a `deps` function) is likewise not read.
  Engineering reason: same as the app-name evaluation deferral --
  faithful handling of the dynamic forms requires the probe-tool
  subprocess path (`erly-project-probe`), and the inline form
  wants a `project/0`-scoped keyword scan whose false-match
  surface is not worth the marginal coverage over the
  function-delegated form that `mix new` generates. The
  function-list form covers the auto-generated and hand-edited
  common case.
- **Full Mix `mix.exs` evaluation.** We cannot run arbitrary
  Elixir; the heuristic scan reads the literal `app: :name`
  pattern in the `def project` block. If a project's `mix.exs`
  computes its app name dynamically (e.g. via a function call),
  we fall back to the directory name. Engineering reason:
  full evaluation requires shelling out to `elixir`, which
  involves subprocess I/O of a different shape from heuristic
  file reading. `erly-project-probe` has shipped for
  dependency-tree capture but does not yet evaluate `mix.exs`
  config.
- **Full rebar.config Erlang term parsing (macros / includes).**
  Dependency extraction parses the `{deps, [...]}` term with a
  small in-crate Erlang-term tokenizer (literal terms only);
  multi-app and app-name detection use a substring heuristic.
  Neither evaluates rebar.config as a full Erlang program: macro
  expansion (`?MACRO`), `{include_lib, "..."}` includes, and
  computed terms are not resolved. Engineering reason: full
  evaluation requires the Erlang preprocessor / term evaluator,
  which involves subprocess I/O of a different shape from
  heuristic file reading. The literal forms cover the common
  single-file `rebar.config`. A
  `erly-erl-term`-driven full parse earns its place when a
  real-world project's deps are macro-expanded or include-driven;
  add it then.
- **Per-environment Mix/rebar3 build profile selection.** v0.1
  always reports the default profile (`dev` for Mix, `default`
  for rebar3). Engineering reason: custom-profile dep sets are
  declared in separate config files (`config/config.exs`,
  `config/dev.exs`, `config/prod.exs` for Mix; `{profiles, [...]}`
  for rebar3) with non-trivial merge semantics that mirror the
  per-app deps deferral. The default profile covers the typical
  analysis case.
- **`apps_path` / `project_app_dirs` extraction.** v0.1
  conventionally checks for an `apps/` directory and treats it
  as an umbrella / multi-app marker. Custom paths declared in
  `mix.exs` (`apps_path`) and `rebar.config` (`project_app_dirs`,
  the canonical rebar3 multi-app key) are detected via heuristic
  scan for the keys; full extraction lives behind a future
  refinement when a real-world project trips it.
- **Mixed-language project handling.** A project can declare
  both Mix and rebar3 (e.g. an Elixir project with rebar3-built
  Erlang deps). v0.1 picks the first matching tool by precedence
  order. A `combine_projects` helper that merges multi-tool
  detection lives in a future release. Engineering reason:
  multi-tool combination semantics are non-obvious (which tool
  owns the source roots? which the BEAM dirs?) and warrant
  their own design pass.
- **Structural `mix.exs` parse via tree-sitter (supersedes substring
  sniffing).** The app-name / umbrella sniffers scan for literal
  substrings (`app: :name`, `apps_path:`). Substring scanning cannot
  model Elixir structure, so `app:` appearing inside a dependency
  tuple, a string literal, or a doc attribute is a false-match hazard
  (mitigated in v0.1 with brace-depth + comment-strip guards, but not
  eliminable). The principled fix is to parse `mix.exs` with
  `erly-elixir-quoted` (which already builds Elixir quoted-expression
  trees) and walk the AST for the top-level keyword list returned by
  `project/0`. Engineering reason / not near-term: the heuristic
  handles the common auto-generated `mix.exs`; the residual cases are
  hand-edited edge files. Unblock trigger: a caller needs faithful
  `mix.exs` analysis AND a layer-rule check confirms `erly-project`
  may depend on `erly-elixir-quoted`. This supersedes the shell-out
  framing of "Full Mix `mix.exs` evaluation" above for the
  static-keyword-list case.

## Definition of done for v0.1

- `Project`, `App`, `Dep`, `SourceRoot`, `BeamDir`,
  `GleamArtefactDir`, `BuildTool`, `ProjectError` types.
- `detect`, `detect_mix`, `detect_rebar3`, `detect_gleam`
  functions implemented.
- Heuristic Mix detection: reads `mix.exs`, extracts `app:` atom
  literal, detects umbrellas via `apps_path:` or presence of
  `apps/`. Falls back to directory name for app name when atom
  literal is absent.
- Heuristic rebar3 detection: reads `rebar.config`, detects
  multi-app via `project_app_dirs:` (the canonical modern
  rebar3 key; see `rebar_dir:project_app_dirs/2`) or presence
  of `apps/`. The legacy `apps_dirs:` / `libs_dirs:` keys
  (rebar2-era) are not implemented; they are out of scope
  unless a real caller surfaces a rebar2-era config that
  needs them. Resolves app name from `src/*.app.src`
  `{application, name, ...}` scan, falling back to directory
  name. (`{app_name, _}` is not a recognised `rebar.config`
  key; rebar3 derives app name from `.app.src` exclusively.)
- Gleam detection: reads `gleam.toml` via the `toml` crate,
  extracts `name`. Falls back to directory name on missing key.
  Enumerates `build/*/erlang/<pkg>/ebin` and
  `build/*/erlang/<pkg>/_gleam_artefacts` directories that
  exist on disk; reports the canonical `dev` path as a watch
  target if nothing has been built yet.
- `detect` tries gleam.toml first, then mix.exs, then
  rebar.config. Returns the first match.
- Declared-dependency extraction: the `deps` vec is populated
  from the build config for all three ecosystems (see
  *Implemented: declared-dependency extraction* under
  *Out of scope*). Each `Dep` carries its name, declared version
  requirement (when present), and source (`Registry` / `Git` /
  `Hg` / `Path` / `Unknown`).
- Real-fixture corpus: at minimum 5 committed project trees
  under `crates/erly-project/tests/fixtures/`:
  - `mix_single/`: single-app Mix project (with a `deps/0`
    function exercising every Mix dep shape).
  - `mix_umbrella/`: umbrella Mix project with two apps.
  - `rebar3_single/`: single-app rebar3 project (with a
    `{deps, ...}` term exercising every rebar3 dep shape).
  - `rebar3_multi/`: multi-app rebar3 project (with root-level
    deps).
  - `gleam_minimal/`: minimal Gleam project (with `gleam.toml`
    declaring version / path / git deps plus a dev-dependency).
  Each fixture is a small, hand-built directory tree with
  realistic config files. Build files exercise the detection
  heuristics; source files are minimal placeholders.
- Per-fixture detection test: `detect(fixture_root)` returns
  `Some(project)` with the expected `name`, `build_tool`, app
  count, source-root count, and declared `deps`.
- Negative test: `detect(some_random_dir)` returns `Ok(None)`.
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`.
- All five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and
  `02-roadmap.md` row updated.

## Trust model

Inputs are user-supplied directories from the user's own
filesystem. Same-access caveat applies. Heuristic scans never
panic on malformed `mix.exs` / `rebar.config` content (return
empty / fallback values, surface via `ProjectError` only on
genuine I/O failure).

## Performance budget

- Workload: per-project-detection. A typical analysis run
  detects once at startup; an LSP server detects once per
  workspace open.
- Budget: under 50 milliseconds per `detect` call on a typical
  project tree. Dominated by directory listing and file reads;
  the heuristic scans themselves are linear in file size.
- Benchmarks: deferred-with-trigger per ADR 0015.

## Test strategy

- **`tests/detect.rs`** (20 tests). Per-fixture detection assertions
  against the 5 committed project trees, plus negative cases, all
  three pairwise precedence tests (gleam>mix, mix>rebar3,
  gleam>rebar3), and per-ecosystem declared-dependency assertions
  (every supported dep shape against the fixture manifests).
- **`tests/unit.rs`** (19 tests). Per-component unit tests with
  hand-built inputs.
- **`src/gleam.rs` inline tests** (13 tests). Gleam detector path
  parsing, version extraction, fallback behaviour, and
  `[dependencies]` / `[dev-dependencies]` extraction.
- **`src/rebar3.rs` inline tests** (24 tests). rebar3 multi-app
  detection, app-name resolution from `.app.src`, and
  `{deps, [...]}` Erlang-term parsing across every dep shape.
- **`src/mix.rs` inline tests** (36 tests). Mix umbrella detection,
  `apps_path:` / `apps/` heuristics, app-name extraction, and
  `deps/0` function-body extraction across every dep shape.
- **No oracle.** This crate performs heuristic detection over
  well-understood filesystem conventions; there is no single
  OTP wire format or upstream oracle-backed decoder to inherit
  from. The "reference implementation" is the build tool's own
  behaviour; for the heuristic paths covered here, real fixtures
  pin the behaviour. Subprocess-driven dependency-tree capture
  lives in `erly-project-probe`, which carries its own
  ADR-0008 oracle.
- **No fuzz target.** Input space is well-bounded by the build
  config file shapes. Fuzzing the heuristic scanner earns its
  place when a real-world project trips it.

## Runtime stance

I/O-allowed (Layer 3): filesystem reads and directory listings
via `std::fs`. No subprocess invocation. No async, no logging,
no salsa. `Send + Sync + 'static` at the public surface (paths,
strings, no live handles). Std-only plus `toml` (for
`gleam.toml`) and `thiserror`. No `unsafe`, no panics on user
input.

## Open questions

1. **Multi-tool combiner.** Prior-art analysers ship a `combine_projects`
   helper that merges Mix + rebar3 detections for projects that
   use both. v0.1 picks the first match by precedence;
   multi-tool combination lands in a future release. The shape
   of that combiner is partly an open question (which tool owns
   conflicting fields).
2. **`apps_path` / `apps_dirs` extraction.** v0.1 detects
   umbrella structure by directory presence; custom paths via
   `apps_path:` config keys land when a real project trips the
   default.
3. **Probe-tool for config evaluation.** `erly-project-probe`
   has shipped for dependency-tree capture. Full config
   evaluation (running `mix` / `rebar3` to evaluate `mix.exs`
   / `rebar.config` with macros and includes) is not yet
   handled by any crate; the shape of that adapter (separate
   crate vs. extension of `erly-project-probe`) is an open
   design question.
## Notes on design choices

- **Heuristics over probe-tool at v0.1.** The roadmap mentions
  "probe-tool approach" but the prior-art reality is heuristic file
  scan. The heuristic approach works without the build tool
  installed (CI, read-only analysis), is faster, and covers the
  90% of projects that follow conventions. Probe-tool is a
  deferred adapter for the long tail.
- **Three detect entry points + a precedence wrapper.** Standard
  `detect_mix` / `detect_rebar3` / `detect_gleam` per-tool
  detectors plus the orchestrating `detect` function. Tool
  builders that want explicit ordering have it; the convenience
  wrapper handles the typical case.
- **`Project` carries paths to watch even for unbuilt
  artefacts.** A caller (LSP, file watcher) wants to know
  where compiled BEAMs *will* land, not just where they
  currently exist. We report the canonical paths; the caller
  filters by existence if they only want present artefacts.
