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
- A common surface across the three build tools so consumers can
  treat "the user's project" uniformly.
- A read-side discovery primitive: file watchers, LSP servers,
  static analyzers, deployment tools all need to know "where does
  the source live, where do the BEAMs land."

The crate's discovery is **filesystem-and-heuristics**, not
subprocess-driven: we read the build configuration files
(`mix.exs`, `rebar.config`, `gleam.toml`) and do a minimal
heuristic scan to extract the project's name, umbrella structure,
and dep declarations. We do **not** invoke `mix`, `rebar3`, or
`gleam` from this crate. The "probe-tool" pattern (run the build
tool, capture its output) is a deferred follow-on; v0.1 ships
heuristic detection because (a) the heuristics are simple and
predictable, (b) they work on machines without the build tool
installed (a frequent state on read-only analysis runs and CI),
and (c) the heuristic discovery captures everything a tool builder
typically needs without subprocess complexity.

The crate is **not** a build system. It does not compile, fetch
dependencies, or execute build steps. It surfaces shape; consumers
do the work.

References:

- `https://hexdocs.pm/elixir/Mix.html` — Mix conventions.
- `https://rebar3.org/docs/` — rebar3 conventions.
- `https://gleam.run/writing-gleam/` — Gleam project structure.
- Prior-art Rust/BEAM analyser project loader —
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
also contains a `mix.exs` (e.g. for downstream Elixir consumers,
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
    /// Direct dependencies declared in the build config. v0.1
    /// always returns an empty vec; dep extraction is deferred
    /// (see *Out of scope -> Deferred*).
    pub deps: Vec<Dep>,
    /// Directories containing source files.
    pub source_roots: Vec<SourceRoot>,
    /// Directories containing compiled BEAM artefacts. Reported
    /// even when not yet built (consumers want a target to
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
    /// Resolved location on disk if the dep has been fetched/
    /// built. `None` for declared-but-not-yet-fetched deps.
    pub root: Option<PathBuf>,
}

pub struct SourceRoot {
    pub path: PathBuf,
    /// Which app this source root belongs to. None for top-level
    /// source roots that don't map to a single app.
    pub app: Option<String>,
}

pub struct BeamDir {
    pub path: PathBuf,
    pub app: Option<String>,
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
}
```

`ProjectError` implements `std::error::Error` and `Display`.

## Out of scope

### Out of domain

- **JavaScript-target Gleam build artefacts.** Gleam supports both
  Erlang and JavaScript targets; this crate enumerates Erlang-target
  artefacts under `build/<env>/erlang/<pkg>/` only. JavaScript-target
  build directories (`build/<env>/javascript/<pkg>/`) are out of domain
  for a BEAM toolbox. A consumer needing JS-target discovery would
  belong in a separate JS-ecosystem tool, not in the BEAM-focused
  erly surface.

- **Subprocess invocation of `mix`, `rebar3`, or `gleam`.** v0.1
  ships heuristic detection. A future "probe-tool" adapter (a
  separate crate, e.g. `erly-project-probe`) shells out for the
  cases heuristics cannot handle (custom config evaluation in
  `mix.exs`, complex rebar config plugins). Out-of-domain for
  this crate because the probe-tool flavour involves I/O of a
  different shape (subprocess, environment variables) and
  belongs in a focused adapter.
- **Building / fetching deps.** Read-only enumeration; we do not
  invoke the build tool. Tool builders that want to ensure a
  project is built drive that themselves.
- **Cross-language linkage analysis.** Whether a Mix project
  declares Erlang deps that resolve to specific OTP libraries is
  a `erly-release`-level concern; this crate surfaces declared
  shape, not resolved shape.
- **Watching the project for changes.** File-system watch is
  consumer-side; we expose paths to watch, not the watcher.
- **TypeSpec / Elixir-Spec / Gleam-type-cache reading.** Those
  live in their respective format crates (`erly-spec`,
  `erly-gleam-cache`). This crate enumerates *where* such
  artefacts live; consumers read them via the format crates.

### Deferred (with engineering reason)

- **Dep extraction from Mix / rebar3 / Gleam configs.** v0.1
  always returns an empty `deps` vec. The field exists on the
  `Project` struct so consumers can read it without conditional
  feature checks once a future release populates it.
  Engineering reason: dependency declarations have shape variation
  across the three tools (Mix's `[{:foo, "~> 1.0"}, {:bar, path:
  "..."}]`, rebar3's nested `{deps, [...]}` with hex / git / path
  refs, Gleam's `[dependencies]` and `[dev-dependencies]` TOML
  sections); a heuristic-clean shape that captures all three
  without false matches deserves its own focused pass with real
  fixtures.
- **Full Mix `mix.exs` evaluation.** We cannot run arbitrary
  Elixir; the heuristic scan reads the literal `app: :name`
  pattern in the `def project` block. If a project's `mix.exs`
  computes its app name dynamically (e.g. via a function call),
  we fall back to the directory name. Engineering reason:
  full evaluation requires shelling out to `elixir` (the
  probe-tool path), which lives in a separate adapter crate.
- **Full rebar.config Erlang term parsing.** We use a heuristic
  string scan rather than parsing rebar.config as Erlang terms
  via `erly-erl-term`. Engineering reason: rebar.config can
  contain arbitrary Erlang including macros and includes (e.g.
  `{include_lib, "..."}`), and the heuristic scan handles the
  90% case (`{deps, [...]}`, `{apps_dirs, [...]}`,
  `{erl_opts, [...]}`). A `erly-erl-term`-driven full parse
  earns its place when a real-world project trips the heuristic;
  add it then.
- **Per-environment Mix/rebar3 build profile selection.** v0.1
  always reports the default profile (`dev` for Mix, `default`
  for rebar3). Custom-profile selection lands when a consumer
  surfaces the need. Engineering reason: the default covers the
  typical analysis case; custom profiles are deployment-shape
  concerns.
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
  hand-edited edge files. Unblock trigger: a consumer needs faithful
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
  multi-app via `apps_dirs:` / `libs_dirs:` / presence of
  `apps/`. Resolves app name from `src/*.app.src`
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
- Real-fixture corpus: at minimum 5 committed project trees
  under `crates/erly-project/tests/fixtures/`:
  - `mix_single/` — single-app Mix project.
  - `mix_umbrella/` — umbrella Mix project with two apps.
  - `rebar3_single/` — single-app rebar3 project.
  - `rebar3_multi/` — multi-app rebar3 project.
  - `gleam_minimal/` — minimal Gleam project (with `gleam.toml`).
  Each fixture is a small, hand-built directory tree with
  realistic config files. Build files exercise the detection
  heuristics; source files are minimal placeholders.
- Per-fixture detection test: `detect(fixture_root)` returns
  `Some(project)` with the expected `name`, `build_tool`, app
  count, and source-root count.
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
- Benchmarks: not earned at v0.1. Same posture as the phase-7.5
  view crates: measurement comes when a consumer surfaces a
  workload the budget needs to be defended against.

## Test strategy

- **`tests/detect.rs`** (13 tests). Per-fixture detection assertions
  against the 5 committed project trees, plus negative cases.
- **`tests/unit.rs`** (19 tests). Per-component unit tests with
  hand-built inputs.
- **`src/gleam.rs` inline tests** (9 tests). Gleam detector path
  parsing, version extraction, and fallback behaviour.
- **`src/rebar3.rs` inline tests** (13 tests). rebar3 multi-app
  detection, app-name resolution from `.app.src`, `apps_dirs` /
  `libs_dirs` paths.
- **`src/mix.rs` inline tests** (23 tests). Mix umbrella detection,
  `apps_path:` / `apps/` heuristics, app-name extraction.
- **No oracle.** This crate performs heuristic detection over
  well-understood filesystem conventions; there is no single
  OTP wire format or upstream oracle-backed decoder to inherit
  from. The "reference implementation" is the build tool's own
  behaviour; for the heuristic paths covered here, real fixtures
  pin the behaviour. The subprocess-driven path is covered by
  `erly-project-probe`, which carries its own ADR-0008 oracle.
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
3. **Probe-tool adapter shape.** When the probe-tool follow-on
   lands, it likely sits in a separate `erly-project-probe`
   adapter crate that shells out to `mix` / `rebar3` / `gleam`
   for the cases heuristics cannot cover.
4. **Public `Project.deps` field always empty at v0.1.** The
   scope doc's Crate-wide shape includes a `pub deps: Vec<Dep>`
   field, but no detector populates it. Surfaced by a workspace-
   wide audit for documented-but-unwired contracts. Two valid
   resolutions: (a) implement dependency parsing from
   Mix/rebar3/Gleam configs (real feature, real scope creep),
   or (b) remove the field from the public surface until the
   parsing is implemented (pre-1.0 simplicity discipline). Pick
   one at the next `erly-project` maintenance pass; the audit
   does not gate that decision.

## Notes on design choices

- **Heuristics over probe-tool at v0.1.** The roadmap mentions
  "probe-tool approach" but the prior-art reality is heuristic file
  scan. The heuristic approach works without the build tool
  installed (CI, read-only analysis), is faster, and covers the
  90% of projects that follow conventions. Probe-tool is a
  deferred adapter for the long tail.
- **Three detect entry points + a precedence wrapper.** Standard
  `detect_mix` / `detect_rebar3` / `detect_gleam` /
  `detect_project` shape. Tool builders that want explicit
  ordering have it; the convenience wrapper handles the typical
  case.
- **`Project` carries paths to watch even for unbuilt
  artefacts.** A consumer (LSP, file watcher) wants to know
  where compiled BEAMs *will* land, not just where they
  currently exist. We report the canonical paths; the consumer
  filters by existence if they only want present artefacts.
