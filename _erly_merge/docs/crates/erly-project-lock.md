# erly-project-lock

Status: ready
Release: v0.1
Layer: 4 (depends on `erly-etf`, `erly-erl-term`,
`erly-source`)

## What this crate is

A typed view over BEAM-ecosystem project lock files: rebar3's
`rebar.lock` (Erlang term file) and Mix's `mix.lock` (Elixir
source map). Both pin transitive dependencies with versions and
checksums for reproducible builds; both encode the same
fundamentally-shaped information in different surface syntaxes.
This crate decodes both into a shared typed `Lockfile` value
(deps + per-dep source + checksums + lock-format version).

The crate decides nothing about whether the locked deps are
*reachable* (do they exist on hex.pm? on the configured
self-hosted hex registry? on the git remote?), whether
checksums *verify* (cryptographic verification is a downstream
concern), or whether the dep graph is *acyclic*; it surfaces
the *shape* of the file. Stewardship matches the other phase-8
view crates.

The named caller is security-audit / reproducibility tooling
that wants to walk pinned deps without invoking rebar3 or mix
as a subprocess. Beyond that, the standard tool-builder test
applies: a developer writing a CVE scanner, an SBOM exporter,
or a "what's actually on the build path" report will reach for
this without prompting.

References:

- `~/github/erlang/rebar3/`:
  - `apps/rebar/src/rebar_config.erl`: canonical
    consume_lock_file shape (the Erlang side reads its own
    output)
  - rebar.lock format documented in rebar3 docs:
    `{LockVsn :: string(), [DepEntry]}` plus optional
    `[{pkg_hash, [...]}, {pkg_hash_ext, [...]}]` second term
- `~/github/elixir-lang/elixir/`:
  - `lib/mix/lib/mix/dep/lock.ex`: canonical write_lock
    shape (the Elixir side reads its own output)
  - mix.lock is an Elixir map literal using keyword-list
    syntax: `%{ "name": Tuple, ... }` (note `:` separator, not
    `=>`). Per `Mix.Dep.Lock.write/2`.
- Sample fixtures:
  - rebar.lock empty: `~/github/erlang/rebar3/rebar.lock`
    (literally `[].`)
  - rebar.lock with hex deps:
    `~/github/zhongwencool/observer_cli/rebar.lock`
  - mix.lock with multiple sources:
    `~/github/bitwalker/uniq/mix.lock`,
    `~/github/elixir-ecto/postgrex/mix.lock`

## Scope

### Crate-wide shape

```text
// Two entry points, one per format. Both produce a Lockfile.
pub fn parse_rebar_lock(bytes: &[u8]) -> Result<Lockfile, LockfileError>;
pub fn parse_mix_lock(bytes: &[u8]) -> Result<Lockfile, LockfileError>;

pub struct Lockfile {
    /// The lock format version string the file declares.
    /// rebar3: e.g. "1.2.0" from the leading `{Vsn, ...}`
    /// tuple. mix: there is no top-level version in the
    /// file; populated as `None`.
    pub format_version: Option<String>,
    /// Locked packages in source order.
    pub packages: Vec<LockedPackage>,
}

pub struct LockedPackage {
    /// Package name (e.g. "phoenix"). String, not Atom: the
    /// names are user-facing and may include characters
    /// outside the atom-friendly set in principle (though
    /// in practice they are atom-like).
    pub name: String,
    /// Where the package comes from.
    pub source: PackageSource,
    /// rebar3-only: the "level" integer (0 = top-level dep,
    /// 1+ = transitive). mix.lock does not encode level
    /// per package; populated as `None`.
    pub level: Option<u32>,
    /// SHA-256 checksum of the package archive (the "outer"
    /// hash in hex parlance). Sourced from `pkg_hash_ext`
    /// (rebar.lock) and hex-tuple position 7 (mix.lock).
    /// Hex-encoded uppercase string for rebar3, hex-encoded
    /// lowercase for mix; this crate preserves the source-file
    /// casing without normalising.
    pub checksum_outer: Option<String>,
    /// SHA-256 checksum of the package contents (the "inner"
    /// hash). Sourced from `pkg_hash` (rebar.lock) and hex-tuple
    /// position 3 (mix.lock). Same casing notes as
    /// `checksum_outer`.
    pub checksum_inner: Option<String>,
}

pub enum PackageSource {
    /// Hex.pm (or a configured hex-format mirror).
    Hex {
        /// Package name as recorded in the source field.
        /// May differ from `LockedPackage::name` in
        /// principle (e.g. when locked under an alias);
        /// preserve verbatim.
        package: String,
        /// Pinned version string (e.g. "1.7.10").
        version: String,
        /// mix only: the build-tool atoms like `[:mix]` /
        /// `[:rebar3]` that appear in mix.lock entries are
        /// surfaced here. Empty for rebar3 (rebar3 does not
        /// encode build tools in the lock file).
        build_tools: Vec<String>,
        /// mix only: the repository identifier (default
        /// "hexpm"). None for rebar3 (rebar3 stores repo
        /// info in rebar.config, not the lock).
        repo: Option<String>,
    },
    /// Git source.
    Git {
        /// Clone URL.
        url: String,
        /// The pinned ref (commit SHA, tag, or branch).
        reference: String,
        /// Optional sub-directory within the cloned repo
        /// (rebar3 `git_subdir`; mix has no analogue at
        /// v0.1: subdirectories surface as None).
        sub_dir: Option<String>,
    },
    /// A source kind we recognise the tag of but do not
    /// model in detail at v0.1. Carries the tag and the
    /// raw payload for forward-compat.
    Unrecognised {
        /// The source-tag atom (e.g. "path", "hg",
        /// "fossil") preserved verbatim.
        tag: String,
        /// The remainder of the source tuple formatted as
        /// a human-readable string. For mix.lock entries
        /// this is raw source text; for rebar.lock entries
        /// it is a Debug-formatted ETF representation.
        /// Lossy; callers needing structured access
        /// prompt this crate to add a dedicated variant.
        payload: String,
    },
}
```

### Error type

```text
pub enum LockfileError {
    /// rebar.lock: top-level term is not the canonical
    /// `{Vsn, [Deps]}` 2-tuple.
    NotLockfileTuple { got: TermDescription },

    /// rebar.lock: a dep entry is not a 3-tuple
    /// `{Name, Source, Level}` or its source field is
    /// malformed.
    BadDepEntry { detail: String },

    /// mix.lock: top-level shape is not a map literal.
    NotMixMap { detail: String },

    /// mix.lock: a map entry's value is not a recognised
    /// tuple shape.
    BadMixEntry { name: String, detail: String },

    /// rebar.lock: the Erlang term-file (ETF) parse failed at
    /// the byte boundary. Typed source preserved end-to-end.
    RebarParse { source: erly_erl_term::ParseError },

    /// mix.lock: the bytes are not valid UTF-8. Typed source
    /// preserved end-to-end.
    MixUtf8 { source: std::str::Utf8Error },

    /// mix.lock: tree-sitter reported syntax errors in the
    /// Elixir map literal. First recovered error carried as a
    /// typed source.
    MixSyntax { source: erly_source::ParseError },
}
```

`TermDescription` is re-exported from `erly-etf`. The three parse-failure
variants carry typed `#[source]` fields rather than a flattened `String`,
matching the closed-adapter per-variant typed-source pattern used by
`erly-appup`, `erly-relup`, `erly-release`, and `erly-app-resource`.

The two typed parse errors are re-exported under aliases, because both
upstream types are spelled `ParseError` and cannot share a name at the
crate root:

```text
pub use erly_erl_term::ParseError as ErlTermParseError;  // RebarParse
pub use erly_source::ParseError as SourceParseError;     // MixSyntax
```

### Behavioural guarantees

1. **Order preservation.** `packages` preserves source order
   for both formats. mix.lock map iteration follows the
   parsed entry order from the tree-sitter walk; rebar.lock
   list order is preserved by `erly-erl-term::parse_term`.
2. **Casing preserved.** rebar3 writes hex-checksum strings
   uppercase; mix writes them lowercase. Neither is wrong;
   we preserve. Callers that need a normalised form
   uppercase / lowercase before comparing.
3. **Unknown source tags do not fail.** The `PackageSource`
   enum covers `Hex`, `Git`, and `Unrecognised` (forward-
   compat catch-all); a new source kind in either tool
   surfaces as `Unrecognised { tag, payload }` rather than
   `BadDepEntry` or `BadMixEntry`. Future versions add
   typed variants when callers surface them.
4. **Empty lockfiles parse to empty `packages`.** rebar3's
   degenerate `[].` and a mix.lock with `%{}` both produce
   `Lockfile { format_version: ..., packages: vec![] }`.
5. **No cross-format normalisation.** A `Hex` package
   parsed from rebar.lock and the same package parsed from
   mix.lock are compared via their `package` + `version`
   fields; the surrounding `LockedPackage` carries
   format-specific fields (`level` / `repo`) honestly.
6. **Both rebar3 top-level shapes supported.** rebar3 emits
   either the versioned tuple `{Vsn, [Deps]}` (hex-only or
   mixed projects with hash attrs) or the "beta" bare-list
   `[Deps]` (git-only, path-only, or any project without
   hash attrs). Per `rebar_config:write_lock_file/2`, the
   shape depends on whether `NewLocks` carries a version
   header. Both decode to a `Lockfile`; the bare-list form
   produces `format_version: None`, the versioned form
   produces `format_version: Some(Vsn)`.
7. **rebar3 `pkg_hash` / `pkg_hash_ext` second-term parsed.**
   When a second top-level term is present and well-formed
   (`[{pkg_hash, [{Name, Hash}]}, {pkg_hash_ext, [{Name, Hash}]}]`),
   `checksum_inner` (from `pkg_hash`) and `checksum_outer`
   (from `pkg_hash_ext`) are populated for each named
   package. An absent or malformed second term leaves
   checksums as `None`; the parse never fails due to
   second-term issues (best-effort enrichment).
8. **Legacy mix.lock hex arities accepted.** The `:hex`
   tuple grew `repo` at position 6 and `outer_checksum` at
   position 7, so lock files that predate those additions
   carry 6- or 7-element tuples. `parse_mix_lock` accepts
   6 elements and up, leaving the absent trailing fields
   `None`. It does not synthesise Hex's `"hexpm"` repo
   default -- the crate reports what the file says. Below 6
   the tuple no longer carries build tools and deps; that is
   malformed input and surfaces as `BadMixEntry`.

## Out of scope

### Out of domain

- **Resolving deps to disk paths.** `_build/` resolution,
  hex cache lookup, git checkout location. All subprocess /
  filesystem work outside this crate's mandate.
- **Checksum verification.** Cryptographic verification
  against downloaded artefacts is a separate concern;
  callers compute SHA-256 and compare.
- **Dep-graph cycle detection.** A graph view over the
  locked deps lives in a future `erly-deps-graph` crate
  (anticipated; not yet on the roadmap).
- **Writing lock files.** rebar3 and mix own their own
  serialisation; we read.
- **Salsa, async, logging.** Sans-io per ADR 0002.

### Deferred (with engineering reason)

- **Mix `:path` source kind.** Local-path deps in
  mix.lock surface as `Unrecognised { tag: "path", .. }`
  at v0.1. *Engineering reason:* relative-path
  resolution against the lockfile's parent directory is
  filesystem work; the path string is preserved in the
  `payload` field. A typed `Path` variant earns its place
  when a caller needs structured access to the path.
- **Mix `:hex` build-tools shape.** The `[:mix]` /
  `[:rebar3]` build-tools list in mix entries is parsed
  and stored in `PackageSource::Hex::build_tools` as a
  `Vec<String>` (atom names). A typed enum
  (`BuildTool::Mix | Rebar3 | Make | Custom(String)`)
  earns its place when a caller wants to filter by
  build tool.
- **Custom hex repos with auth tokens.** Some mix.lock
  files carry private-repo references. The `repo` field
  surfaces them by name; auth-token retrieval is caller
  responsibility.

## Definition of done for v0.1

- `Lockfile`, `LockedPackage`, `PackageSource`,
  `LockfileError` types with the documented fields.
- Two entry points (`parse_rebar_lock`, `parse_mix_lock`)
  implemented; each total over its input shape.
- Unit tests cover:
  - rebar.lock: empty (`[].`); single hex package;
    multiple hex packages; git package; git_subdir
    package; unknown source-tag tolerated.
  - mix.lock: empty `%{}`; single hex entry; git entry;
    multiple entries; unknown-source-tag entry tolerated;
    map with trailing comma; map without trailing comma.
  - Each `LockfileError` variant reachable.
- Real-fixture corpus under
  `crates/erly-project-lock/tests/fixtures/`:
  - `observer_cli_rebar.lock` (rebar3 hex deps; copy from
    `~/github/zhongwencool/observer_cli/rebar.lock`)
  - `rebar3_empty_rebar.lock` (the degenerate `[].`
    case; copy from `~/github/erlang/rebar3/rebar.lock`)
  - `rebar3_git_deps_rebar.lock` (beta-format bare-list
    rebar.lock with 10 git deps in `{git, Url, {ref, Sha}}`
    shape; copy from `~/github/erlang/rebar3/apps/rebar/test/
    rebar_unlock_SUITE_data/rebar.lock`)
  - `uniq_mix.lock` (mix.lock with multiple hex deps;
    copy from `~/github/bitwalker/uniq/mix.lock`)
  - `postgrex_mix.lock` (mix.lock with hex + transitive
    deps; copy from
    `~/github/elixir-ecto/postgrex/mix.lock`)
  Fixtures regenerate via
  `cargo xtask gen-project-lock-fixtures`.
- Real-fixture tests assert each parses to a `Lockfile`
  with the expected package count and a spot-check of
  one package's `name`, `source`, and `checksum_outer`.
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`.
- All five workspace gates green.
- Scope-doc Status set to `ready`; per-crate at-a-glance
  row in `02-roadmap.md` updated.

## Trust model

Per format-crate tier. Inputs are user-supplied lock
files from the user's own toolchain. Same-access caveat.
Parser fails clean on malformed input (returns `Err`,
never panics).

## Performance budget

- **Workload.** Per-lockfile. Typical lockfiles are
  tens to a few hundred entries; reading one at audit
  time is the realistic upper bound.
- **Budget.** Under 1 millisecond per parse on a typical
  ~50-entry lockfile. Bounded by `erly-erl-term` (for
  rebar) or `erly-source` tree-sitter walk (for mix).
- **Benchmarks.** Deferred per ADR 0015. Trigger is a
  workload that audits hundreds of lockfiles per second.

## Test strategy

- **`tests/rebar_lock.rs`** (15 tests): per-shape decode tests
  with hand-constructed source bytes; per-error-variant tests.
- **`tests/mix_lock.rs`** (21 tests): per-shape decode tests
  with hand-constructed source bytes; per-error-variant tests.
- **`tests/realfixture.rs`** (5 tests): committed lock
  files, parsed and asserted per the DoD.
- **No oracle.** Per ADR 0010, this crate is a typed
  projection over `erly-erl-term` / `erly-source`
  outputs; both have their own oracles.

## Runtime stance

`Send + Sync + 'static`; sans-io per ADR 0002.

## Open questions

1. **Mix `:path` source kind typed variant.** Earns
   its place when a caller needs local-path resolution.
2. **Cross-format dep-graph view.** A `DepGraph` view
   over `Vec<Lockfile>` (for monorepos with both
   rebar3 and mix lockfiles) would let callers see
   the unified picture. v0.1 ships per-file parsing;
   the graph view earns its place when a monorepo-aware
   caller surfaces.

## Notes on design choices

- **Two entry points, one shared `Lockfile` value.** The
  alternative is `parse(bytes, format: LockFormat)` with
  the format detected by filename heuristic. We picked
  separate entry points because the formats are
  syntactically incompatible and the wrong-format error
  shape would be ugly; tool builders dispatching by
  filename pass to the right entry point themselves.
- **`level` and `repo` as `Option`.** rebar3 has level,
  mix doesn't; mix has repo, rebar3 doesn't. Carrying
  both as `Option` honestly surfaces "not present in this
  format" without the caller needing to know which
  format the value came from.
- **`Unrecognised` source variant.** Both tools may add
  source kinds in the future. Forward-compat as a
  catch-all is cheaper than a parse failure; callers
  needing a typed variant request one.
- **Strings, not Atoms, for package names.** Lock-file
  names are user-facing identifiers; the
  `erly-symbols::Atom` cap (255 chars) is unnecessary
  here, and atom interning costs without benefit since
  these strings are rarely compared at hot-path
  frequency.
