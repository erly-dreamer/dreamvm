# erly-project-probe

Status: ready
Release: v0.1
Layer: 4 (depends on `erly-project` at layer 3)

## What this crate is

A subprocess adapter for `erly-project`. Where `erly-project`
discovers project layout via filesystem heuristics with no
subprocess invocation, `erly-project-probe` shells out to
`mix deps.tree`, `rebar3 tree`, and `gleam deps list` /
`gleam deps tree` to capture the **authoritative** dependency
trees that the build tools themselves resolve.

The split exists because filesystem heuristics and subprocess
invocation are different I/O modalities with different trust
profiles, different failure shapes, and different toolchain
requirements. `erly-project` works on machines without the
build tool installed (CI, read-only analysis); a probe-tool
adapter assumes the relevant tool is on `PATH` and behaves as
a focused crate so the heuristic discovery stays clean.

Tool builders reach for this crate when they need:

- Authoritative resolved dependency versions, including
  transitive deps. The heuristic config-file scan in
  `erly-project` reports declared deps; this crate reports
  what the build tool actually resolves.
- The full transitive dep tree, not just direct deps. Required
  for security auditors, license scanners, build-reproducibility
  tools, and supply-chain analysis.
- A common Rust surface across the three build tools so
  callers can treat dependency-resolution output uniformly,
  with the build-tool asymmetries surfaced (not hidden) where
  they exist.

This crate **is** subject to the differential-oracle discipline
(ADR 0008). Each build tool's output is its canonical reference
implementation -- our parser must reproduce the structure of what
the tool emits, byte-for-byte where possible, with an oracle that
captures verbatim tool output against pinned `mise.toml`
toolchains. Format drift in any of the three tools surfaces as
an oracle diff.

References:

- Mix deps tree:
  `~/github/elixir-lang/elixir/lib/mix/lib/mix/tasks/deps.tree.ex`,
  `~/github/elixir-lang/elixir/lib/mix/lib/mix/utils.ex`
  (`print_tree/3`, lines 367-424).
- rebar3 tree:
  `~/github/erlang/rebar3/apps/rebar/src/rebar_prv_deps_tree.erl`
  (`print_children/4`, lines 61-79).
- Gleam:
  `~/github/gleam-lang/gleam/compiler-cli/src/dependencies.rs`
  (`list_manifest_packages`, `list_dependencies_tree`).

## Scope

A single crate exposing per-tool subprocess wrappers, typed
parsed outputs, a sans-io text-parser surface for each tool, and
a typed `ProbeError`. The subprocess wrappers and the pure
parsers are separate entry points so callers can run a wrapper
end-to-end OR feed captured tool output into the parser without
spawning a subprocess.

The crate root re-exports `erly_project::Project`: `probe_deps` takes
one, so a caller needs no direct `erly-project` dependency to build the
argument.

### Input shape

```text
/// Subprocess wrappers. Each runs the corresponding build tool
/// in `root`, captures its stdout/stderr/exit code, classifies
/// the result, and returns either a `DepTree` (success) or a
/// `ProbeError` (any failure, including "no project here").
pub fn mix_deps_tree(root: &Path) -> Result<DepTree, ProbeError>;
pub fn rebar3_tree(root: &Path) -> Result<DepTree, ProbeError>;
/// `rebar3 tree --verbose`: prints the bare SCM URL for git/hg
/// deps in place of the `git repo` / `hg repo` marker. Populates
/// `SourceTag::Git.url`. Trade-off: verbose output drops the
/// VCS-kind marker, so hg deps report as `Git` and `ref_` is
/// `None`; use the non-verbose `rebar3_tree` for git-vs-hg.
pub fn rebar3_tree_verbose(root: &Path) -> Result<DepTree, ProbeError>;
pub fn gleam_deps_tree(root: &Path) -> Result<DepTree, ProbeError>;

/// Flat resolved-package list (Gleam only). Cheaper than tree
/// when the caller just wants "what packages are pulled in."
pub fn gleam_deps_list(root: &Path) -> Result<Vec<ResolvedDep>, ProbeError>;

/// Convenience adapter: dispatches based on `Project::build_tool`.
/// Available when `erly-project` is in the caller's deps anyway.
pub fn probe_deps(project: &Project) -> Result<DepTree, ProbeError>;

/// Pure parsers. Take captured tool output, return parsed trees.
/// Sans-subprocess; testable without a toolchain.
pub fn parse_mix_deps_tree(text: &str) -> Result<DepTree, ParseError>;
pub fn parse_rebar3_tree(text: &str) -> Result<DepTree, ParseError>;
pub fn parse_gleam_deps_tree(text: &str) -> Result<DepTree, ParseError>;
pub fn parse_gleam_deps_list(text: &str) -> Result<Vec<ResolvedDep>, ParseError>;
```

The subprocess wrappers accept a project root (`&Path`) directly
rather than requiring a `Project` value, so callers that
already know the build tool can call the right wrapper without
running detection again. `probe_deps` is the convenience for
callers that have a `Project` in hand.

### Output shape

```text
pub struct DepTree {
    /// The project's own root entry, read verbatim from the first
    /// line of the tool's output. Umbrella Mix and multi-app
    /// rebar3 projects are reported as the umbrella / workspace
    /// name (whatever the tool emits at the root line); the
    /// per-app structure is reflected through the `children`
    /// chain rather than a synthetic container.
    pub root: DepNode,
}

pub struct DepNode {
    pub name: String,
    pub version: VersionSpec,
    pub source: SourceTag,
    /// Mix only: `true` when Mix appended ` *override*` after the
    /// source-tag paren. Always `false` for rebar3 and Gleam.
    pub is_override: bool,
    pub children: Vec<DepNode>,
}

/// What kind of version string the tool reported.
///
/// Mix `deps.tree` reports the *requirement* declared in
/// `mix.exs` (e.g. `~> 1.4`), not the resolved/pinned version --
/// the latter requires reading `mix.lock`, which is out of
/// scope for this crate. rebar3 and gleam report the resolved
/// pinned version. Callers must handle both shapes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionSpec {
    /// The tool emitted no version for this node. Mix's root
    /// line and Mix path-deps (which omit a version specifier)
    /// land here.
    None,
    /// A version requirement spec (Mix only): `~> 1.4`,
    /// `>= 1.0 and < 2.0`, etc.
    Requirement(String),
    /// A resolved pinned version: `1.4.2`, `2.12.0`, etc.
    Pinned(String),
}

/// What the build tool said about where the dep came from.
///
/// `Unknown` is forward-compat: any tag the build tool
/// introduces post-pin shows up here rather than as a parse
/// error, so a future tool release does not break callers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceTag {
    /// Hex package (default for Mix and rebar3 hex deps).
    Hex,
    /// Git dep. `url` populated when the tool emits it (Mix git
    /// deps carry url + ref; `rebar3 tree --verbose` carries the
    /// url only). rebar3's verbose output prints the bare source
    /// URL for both git AND hg deps with no VCS-kind marker, so a
    /// verbose URL folds into this variant; `ref_` stays `None`
    /// because verbose output does not carry the ref.
    Git { url: Option<String>, ref_: Option<String> },
    /// Mercurial dep. Populated only from rebar3's non-verbose
    /// `hg repo` marker (verbose output is indistinguishable from
    /// git and lands in `Git`). Distinct from Git so downstream
    /// callers can dispatch on VCS kind.
    Hg { url: Option<String>, ref_: Option<String> },
    /// Local path dep. The `PathBuf` is whatever the build tool
    /// emits verbatim; for Mix's `(path repo)` tag the parser
    /// stores the entire emitted string as-is rather than
    /// special-casing the literal.
    Path(PathBuf),
    /// rebar3 `_checkouts` dep.
    CheckoutApp,
    /// The project app itself. rebar3 emits `(project app)`
    /// explicitly; Mix's root has no source tag and the parser
    /// synthesises this for shape uniformity.
    ProjectApp,
    /// Verbatim tag string (forward-compat for tags we don't
    /// classify yet, e.g. a future Mix `"hex package, override"`).
    Unknown(String),
}

/// Flat resolved-package entry for `gleam deps list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDep {
    pub name: String,
    pub version: String,
}
```

### Error type

```text
#[derive(Debug)]
pub enum ProbeError {
    /// Could not spawn the build tool. Tool not on PATH, or
    /// underlying OS error.
    Spawn { tool: ToolKind, source: io::Error },
    /// Build tool exited non-zero. The variant carries the raw
    /// exit code, stdout, and stderr verbatim and performs no
    /// classification of its own. Mix and gleam emit exit 1 both
    /// for "not a project here" and for genuine resolution
    /// failures; callers needing to distinguish must match on the
    /// stderr content themselves.
    NonZeroExit {
        tool: ToolKind,
        code: Option<i32>,
        stdout: String,
        stderr: String,
    },
    /// rebar3 returned exit 0 but stdout was empty (its way of
    /// saying "this is not a rebar3 project"). Distinct from
    /// "no deps in this project" because the project app line
    /// is always emitted.
    NotARebar3Project { root: PathBuf },
    /// Tool output did not parse against our expected grammar.
    /// Includes line number and a detail string for diagnosis.
    Parse { tool: ToolKind, line: usize, detail: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind { Mix, Rebar3, Gleam }

#[derive(Debug)]
pub struct ParseError {
    pub tool: ToolKind,
    pub line: usize,
    pub detail: String,
}
```

`ProbeError` and `ParseError` implement `std::error::Error` and
`Display`.

## Out of scope

### Out of domain

- **`mix.lock` / `rebar.lock` parsing.** Lockfile parsing is a
  format-crate concern (Erlang term, but with deep tool-
  specific semantics: `{:hex, _, "1.4.2", "...", ...}` tuples
  for Mix). It lives in `erly-project-lock`, the focused format
  crate that parses both `mix.lock` and `rebar.lock` into a
  shared `Lockfile` view (`parse_mix_lock` / `parse_rebar_lock`).
  This crate is for what the build *tool* tells us, via
  subprocess.
- **`mix deps` output (resolved pins).** The `mix deps`
  command lists resolved versions in a less-structured prose
  format than `deps.tree`. The same pinned versions live in
  `mix.lock`, which `erly-project-lock` parses into a typed
  view. Running `mix deps` as a subprocess to recover pins
  that the lockfile already holds is redundant with the
  lockfile crate.
- **Mix DOT format (`--format=dot`).** Mix can emit the
  dependency tree as a DOT graph. The plain format already
  yields the full structured `DepTree`; DOT is a redundant
  serialization of the same tree with no additional
  information. Rendering a `DepTree` to DOT (or any other
  graph format) is the caller's concern.
- **Calling the build tool to fetch / compile / publish.** This
  crate runs read-only diagnostic subcommands. Triggering builds
  is the caller's job.
- **Cross-tool unification.** Where Mix shows requirement specs
  and rebar3 / gleam show pinned versions, we surface the
  asymmetry via `VersionSpec`; we do not paper over it. A
  caller that wants "all deps as pinned versions" must
  combine this crate's output with lockfile reads.
- **Build-tool installation / discovery.** If `mix` / `rebar3` /
  `gleam` is not on PATH, we return `ProbeError::Spawn`. The
  caller decides whether to install, vendor, or fail.
- **Hex / Git / SCM resolution.** We surface the source tag the
  build tool emitted; we do not look up package metadata
  ourselves.
- **Gleam `--invert` and `--package` filter flags.** These
  filter the tree to "what depends on X" or "subtree rooted at
  X." Both are computable from the full `DepTree` this crate
  already returns; a pass-through flag is sugar, not a domain
  capability the structured output lacks.

### Deferred (with engineering reason)

- **Concurrent multi-tool probing.** A multi-language workspace
  (Mix project with a Gleam sub-package) may want to probe
  both tools and merge the results. Engineering reason: the
  merged-tree shape depends on how `erly-project` resolves
  multi-tool project discovery (open question 1 in that
  crate's scope doc); the combiner cannot be designed here
  before the upstream question is answered.

### Implemented: `rebar3 tree --verbose` SCM URLs

`rebar3 tree --verbose` prints the bare source URL for git/hg
deps in place of the `git repo` / `hg repo` marker (verified
against `rebar_prv_deps_tree:type/2`, which emits
`io_lib:format("~ts", [element(2, Source)])` -- the URL only --
under `--verbose`). `parse_rebar3_source_tag` recognises a
URL-shaped tag (via the shared `scm_url::has_scm_uri_scheme`
helper) and populates `SourceTag::Git { url: Some(_), ref_: None }`;
the `rebar3_tree_verbose` subprocess wrapper drives the flag
end-to-end. The earlier framing (verbose emits `(git /url ref)`
and the fix is "moderate, not blocking") was inaccurate on two
counts: the real verbose tag is URL-only (no VCS-kind marker, no
ref), and the wiring is small, so per the scope-and-completeness
discipline it is done in-release, not deferred.

Two consequences of rebar3's lossy verbose output, documented on
the `SourceTag` variants and the `rebar3_tree_verbose` wrapper:
verbose output cannot distinguish git from hg (both print a bare
URL), so an hg dep under `--verbose` reports as `Git`; and the ref
(`{branch, _}` / `{tag, _}` / `{ref, _}`, i.e. `element(3, Source)`)
is dropped, so `ref_` stays `None`. The non-verbose `rebar3_tree`
remains the only path that classifies a dep as `SourceTag::Hg`.

## Definition of done for v0.1

- `DepTree`, `DepNode`, `VersionSpec`, `SourceTag`,
  `ResolvedDep`, `ToolKind`, `ProbeError`, `ParseError` types.
- `mix_deps_tree`, `rebar3_tree`, `rebar3_tree_verbose`,
  `gleam_deps_tree`, `gleam_deps_list`, `probe_deps` subprocess
  wrappers.
- `parse_mix_deps_tree`, `parse_rebar3_tree`,
  `parse_gleam_deps_tree`, `parse_gleam_deps_list` pure
  parsers.
- Per-tool subprocess invocation:
  - Mix: `mix deps.tree --format=plain` from project root.
    (Note: `MIX_QUIET=1` suppresses the tree itself in addition to
    progress messages, so we do not set it; `--format=plain` is
    locale-independent ASCII and Mix routes locale warnings to
    stderr.)
  - rebar3: `rebar3 tree`, with ANSI codes stripped from stdout
    and `\x{NNNN}` Latin-1 escape sequences decoded to UTF-8
    codepoints before grammar matching.
  - gleam: `gleam deps tree` and `gleam deps list`.
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`.
- Real-fixture corpus: at minimum 3 committed project trees
  under `crates/erly-project-probe/tests/fixtures/projects/`:
  - `mix_demo/` -- Mix project with 2 hex deps (one with
    transitives).
  - `rebar3_demo/` -- rebar3 project with 1 hex dep that has
    transitives.
  - `gleam_demo/` -- Gleam project with `gleam_stdlib` and one
    additional dep.
- Differential oracle (ADR 0008): captured tool output committed
  under `crates/erly-project-probe/tests/fixtures/oracle/`,
  one file per (fixture, tool, subcommand). Generated by
  `cargo xtask gen-project-probe-oracle`, which runs the
  pinned-toolchain build tools against each fixture and writes
  the verbatim stdout.
- Per-fixture parser test: load oracle file, run pure parser,
  assert structure matches expected tree.
- Negative parser tests: malformed inputs return
  `ParseError` rather than panicking.
- All five gates green (fmt, build, clippy, test, check-layers).
- Scope-doc Status set to `ready` (Release: v0.1) and
  `02-roadmap.md` row updated from `anticipated` to `v0.1
  ready`.

## Trust model

Inputs are user-supplied paths to the user's own project trees.
Same-access caveat applies. Build-tool stdout is treated as
trusted output from a tool the user installed; we do not defend
against an attacker-controlled `mix` / `rebar3` / `gleam` binary.
Parser invariants (depth caps, line-length sanity) are
correctness bounds, not security limits.

## Performance budget

- Workload: per-project probe. Typical analysis run probes once
  per project at startup; CI auditors might probe many projects
  in sequence. The dominant cost is the build tool itself
  (`mix deps.tree` does dep resolution if no lockfile exists).
- Budget: parsing under 50 milliseconds for projects with up to
  500 transitive deps (the wrapper itself; subprocess time is
  the caller's concern). Subprocess invocation overhead is
  whatever the OS reports.
- Benchmarks: not earned at v0.1. Same posture as the
  phase-7.5 view crates: measurement comes when a caller
  surfaces a workload the budget needs to be defended against.

## Test strategy

- **`tests/unit.rs`** (49 tests). Per-parser happy-path and
  per-error-variant tests using small constructed inputs,
  including the `rebar3 tree --verbose` SCM-URL cases.
- **`tests/parse.rs`** (4 tests, ADR 0008 oracle). Loads committed
  oracle output from `tests/fixtures/oracle/`, feeds it through the
  pure parsers, and asserts the resulting `DepTree` structure.
  Regenerated by `cargo xtask gen-project-probe-oracle` against the
  `mise.toml` pinned toolchain.
- **`tests/live.rs`** (4 tests, self-skip). Shells out to each tool
  via the wrapper and runs the same assertion. Each test calls
  `tool_available(name)` at entry and returns early (without failing)
  when the binary is not on PATH. Runs automatically in
  `cargo test --workspace` when `mise install` has been run;
  no `--ignored` flag is needed or used.
- **`src/latin1_escape.rs` inline tests** (9 tests). Unit tests
  for the Latin-1 escape sequence decoder (the rebar3 stdout
  normaliser).
- **`src/rebar3.rs` inline tests** (3 tests). Unit tests for
  ANSI strip helpers.
- **No round-trip property test.** This crate is a one-way
  reader: it parses tool output, it does not write tool output.
  Round-trip is not a property here.
- **No fuzz target.** Input space is well-bounded by the build
  tool's own output grammar; fuzzing earns its place if a
  real-world tool output trips the parser.

## Runtime stance

I/O-allowed (Layer 4): subprocess invocation via
`std::process::Command`, plus filesystem reads inherited from
`erly-project`. No async, no logging, no salsa. `Send + Sync +
'static` at the public surface. Std-only plus `erly-project`
and `thiserror`. No `unsafe`, no panics on user input or tool
output.

## Open questions

1. **Mix pinned-version convenience.** Mix's `deps.tree`
   reports requirements, not pins; pinned versions live in
   `mix.lock`. `erly-project-lock` parses `mix.lock` and is
   the canonical source for Mix pins. Whether this crate
   should grow a convenience helper that merges tree output
   with lockfile pins in one call is open: it depends on
   whether callers want the merge done for them or prefer to
   compose the two crates explicitly.
2. **Multi-tool combiner.** When a Mix project contains a Gleam
   sub-package or vice versa, how do callers want the
   combined tree? Open in `erly-project` (multi-tool
   combiner question 1 there); this crate inherits the same
   open question for its own `probe_deps` shape.
3. **rebar3 Latin-1 normalisation.** v0.1 decodes `\x{NNNN}`
   escape sequences before grammar matching; if a future rebar3
   release switches to real UTF-8 emission (or back), the
   parser must handle both. The decoder shipped in v0.1
   accepts both representations indifferently for forward-
   compat. Whether this stays a single parser or splits into
   "modern rebar3" and "Latin-1 rebar3" parsers depends on
   whether rebar3 ever stabilises this.

## Notes on design choices

- **Per-tool wrappers + a convenience dispatch.** Three
  per-tool entry points let callers pick directly without
  detection. `probe_deps(project)` is the wrapper for the
  `Project`-in-hand case. Mirrors `erly-project`'s `detect`
  shape.
- **Pure parsers exposed.** The pure-text parsers are
  reachable on the public surface so callers can test their
  pipelines without a real toolchain (CI sandboxes, embedded
  use cases). Also makes our own oracle tests subprocess-free.
- **VersionSpec enum, not a normalisation layer.** Where Mix and
  rebar3 disagree about whether to report requirement-spec or
  pinned-version, we surface the asymmetry rather than
  pretending it does not exist. A caller that wants "all pins"
  has a decision to make (read `mix.lock` themselves, or accept
  Requirement-spec for Mix); the type forces the choice into
  the open.
- **`SourceTag::Unknown(String)` for forward-compat.** New tag
  strings introduced by future tool releases land in `Unknown`
  rather than as parse errors. Tag set drift is observable via
  the oracle diff at regeneration time.
- **`--format=plain` for Mix at v0.1.** ASCII-only, locale-
  independent, parser-friendly. The pretty UTF-8 format adds
  the Latin-1 escape problem when the Erlang VM runs in a
  Latin-1 locale; plain sidesteps that entirely.
