# rizer-app-resource

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; depends on `rizer-symbols`,
`rizer-etf`, and `rizer-erl-term`)

## What this crate is

A view over the typed term shape of an Erlang `.app` (and
`.app.src`) resource file: the single `{application, AppName,
Properties}` 3-tuple every OTP application carries, enumerating
the application's modules, registered names, dependencies, and
runtime-mod callback. Input is a `rizer_etf::Term` (when the value
already lives as ETF in a release tarball or is constructed
in-memory) or raw source bytes (the typical case -- `.app` files
ship as text). Output is a typed `App` value with each property
modelled as a typed field on a `pub struct`.

The crate decides nothing about whether the application is
*runnable*, whether its declared `applications` dependencies are
*satisfiable*, or whether the listed modules *exist* on disk; it
surfaces the *shape* of the resource file, normalised once so
consumers do not redo the per-property sifting work. Stewardship
matches the other phase-6 view crates (`rizer-appup`, `rizer-
relup`, `rizer-release`).

This is the first crate of phase 7.5 (focused-toolbox follow-on).
The named consumer is `rizer-hcr-safety`'s deferred supervision-
tree-aware findings (`docs/crates/rizer-hcr-safety.md` Out-of-
scope / Deferred section: "Detecting [child specs whose Module is
the module being upgraded] requires walking the release's `.app`
files for child specs and is a layer of release-shape interpretation
we defer until `rizer-app-resource` (anticipated) ships."). Beyond
that named consumer, the crate also serves the standard tool-builder
test: a developer writing a release-graph linter, a dependency
auditor, or an LSP completion provider for `applications` lists
will reach for this crate without prompting from rizer.

Reference: `lib/kernel/doc/references/app.md` (the canonical
property catalogue -- regenerable via `mise current`),
`lib/sasl/src/systools_make.erl::check_app/2` (OTP's reference
validator -- the load-bearing semantics for what counts as a
well-formed `.app` resource), `lib/kernel/src/application.erl`
(the public-facing API: `application:get_key/2`, `application:
get_all_key/1`).

This crate is **not** a wire-format or protocol crate; ADR 0008's
differential-oracle discipline applies via the view-crate
inheritance pattern of ADR 0010. The `from_term` and `from_source_bytes`
entry points are exercised by real-fixture round-trip plus
property tests; oracle coverage is inherited from `rizer-erl-term`
(source-bytes path) and `rizer-etf` (term path).

## Scope

A single crate exposing a typed `App` value, typed property
types, two entry points (`from_term` accepting `&rizer_etf::Term`
and `from_source_bytes` accepting raw bytes), and a typed
`AppResourceError` for malformed input.

### Input shape

```text
pub fn from_term(term: &rizer_etf::Term) -> Result<App, AppResourceError>;
pub fn from_source_bytes(bytes: &[u8]) -> Result<App, AppResourceError>;
```

`from_term` accepts the canonical 3-tuple `{application, Name,
Properties}` shape; foreign shapes return
`AppResourceError::NotApplicationTuple`.

`from_source_bytes` parses raw `.app` or `.app.src` source bytes
via `rizer_erl_term::parse_term` and routes the resulting term
through `from_term`. Source-level parse failures surface as
`AppResourceError::SourceParse { detail: String }` carrying the
underlying parser's diagnostic.

### Output shape

```text
pub struct App {
    pub name: rizer_symbols::Atom,

    /// Free-form description text. Present in well-formed app
    /// resources but not required by the parser; missing entries
    /// surface as `None`.
    pub description: Option<String>,

    /// Application version. Mix-style `.app.src` files use a
    /// literal string (often `"%VSN%"` pre-substitution);
    /// rebar3 ecosystem files use directive shapes that rebar3
    /// resolves at build time. See [`Vsn`].
    pub vsn: Option<Vsn>,

    /// Modules the application owns. Order is preserved from
    /// the source. Duplicate detection is *not* performed at
    /// parse time; consumers checking for duplicates run their
    /// own pass over `modules`.
    pub modules: Vec<rizer_symbols::Atom>,

    /// Globally registered names the application's processes
    /// expect to claim. Used by the release_handler to detect
    /// name collisions across applications.
    pub registered: Vec<rizer_symbols::Atom>,

    /// Other applications this application depends on at start
    /// time. Order is preserved (start order matters for
    /// release_handler).
    pub applications: Vec<rizer_symbols::Atom>,

    /// Application environment as a key/value list. Values are
    /// arbitrary terms; the parser carries them through as
    /// `rizer_etf::Term` rather than imposing a typed shape.
    pub env: Vec<(rizer_symbols::Atom, rizer_etf::Term)>,

    /// `{Module, StartArgs}` callback for an active application.
    /// `None` when the property is omitted entirely or declared as
    /// the degenerate `{mod, []}` shape (some library applications
    /// use this form; OTP's `systools_make:check_app/2` accepts it).
    pub mod_callback: Option<ModCallback>,

    /// Start phases as a list of `{Phase, PhaseArgs}` pairs, or
    /// `None` for applications that omit the property. OTP also
    /// allows the literal atom `undefined` in this slot, which
    /// surfaces as `None`.
    pub start_phases: Option<Vec<StartPhase>>,

    /// Applications that share this application's process tree
    /// at the supervision-tree level. Distinct from `applications`,
    /// which are start-time dependencies.
    pub included_applications: Vec<rizer_symbols::Atom>,

    /// OTP-26+ `runtime_dependencies` property: a list of
    /// `"AppName-X.Y"` strings, each naming a runtime
    /// dependency at a minimum-version level. The strings are
    /// surfaced verbatim from the source; typed parsing into
    /// (AppName, Version) pairs is deferred.
    pub runtime_dependencies: Vec<String>,

    /// Per-call surface declarations (`api_funs` property),
    /// if present. Each entry is a `(Name, Arity)` pair.
    /// Yields an empty `ApiSurface` when the property is absent.
    pub api_funs: ApiSurface,

    /// All other properties not pulled into a typed field. Keys
    /// are atoms, values are arbitrary `rizer_etf::Term` values.
    /// Order is preserved from the source. Vendor-specific keys
    /// (e.g. `{licenses, [...]}`, `{links, [...]}`) flow here.
    pub other: Vec<(rizer_symbols::Atom, rizer_etf::Term)>,
}

pub struct ModCallback {
    pub module: rizer_symbols::Atom,
    /// Start arguments passed to `Mod:start/2`. Arbitrary
    /// terms; the parser does not interpret them.
    pub args: Vec<rizer_etf::Term>,
}

pub struct StartPhase {
    pub phase: rizer_symbols::Atom,
    /// Phase arguments passed to `Mod:start_phase/3`.
    pub args: Vec<rizer_etf::Term>,
}

/// The declared external-call surface from the `api_funs` property.
/// Wraps `Vec<(Atom, u8)>` with `is_empty`, `len`, `iter`, and
/// `into_vec` accessors. Constructed via `ApiSurface::new(pairs)`;
/// `ApiSurface::default()` yields the empty surface. See Open
/// question 2 for the OTP provenance status.
pub struct ApiSurface(/* ... */);

/// Application `vsn` slot. Mix-style files use [`Vsn::Literal`];
/// rebar3 ecosystem files use directive shapes per
/// `~/github/erlang/rebar3/apps/rebar/src/rebar_utils.erl::vcs_vsn_cmd/3`.
pub enum Vsn {
    Literal(String),
    /// Bare VCS atom (`git`, `hg`, `semver`, ...).
    Vcs(rizer_symbols::Atom),
    /// `{cmd, ShellCommand}` -- rebar3 runs the command at build time.
    Cmd(String),
    /// `{file, FileName}` -- rebar3 reads the file at build time.
    File(String),
    /// `{VCS, Args}` -- arbitrary VCS resource directive
    /// (e.g. `{git, short}`, `{git, long}`).
    VcsTagged { vcs: rizer_symbols::Atom, args: rizer_etf::Term },
}
```

### Error type

```text
pub enum AppResourceError {
    /// The top-level term is not the canonical 3-tuple
    /// `{application, Name, Properties}`.
    NotApplicationTuple,

    /// The application name slot is not an atom.
    NameNotAtom,

    /// The properties slot is not a proper list.
    PropertiesNotList,

    /// A property entry is not a `{Key, Value}` 2-tuple.
    PropertyNotKeyValue,

    /// A typed property's value has the wrong shape (e.g.
    /// `modules` is not a list of atoms, `vsn` is not a string).
    PropertyValueShape {
        property: &'static str,
        detail: String,
    },

    /// Source-level parse error from `rizer-erl-term`.
    SourceParse { detail: String },
}
```

`AppResourceError` implements `std::error::Error` and `Display`.
The `detail` string for `SourceParse` is the
`rizer_erl_term::ParseError`'s `Display` rendering -- it carries
line/column information when available.

### Pretty-printer

```text
pub fn render(app: &App) -> String;
```

Renders an `App` back to canonical `.app` source text. Round-trip
is a property-test invariant: `from_source_bytes(&render(&app)) ==
Ok(app.clone())`. Atom quoting follows `rizer_symbols::push_atom_name`.

## Out of scope

### Out of domain

- **Validating `applications` dependencies.** Whether each
  declared dependency exists on the build path / install is a
  release-shape question, not a per-application-resource one.
  Lives in `rizer-release` (which walks the full release graph)
  or a future `rizer-project` consumer.
- **Module-existence checking.** Whether each atom in `modules`
  has a corresponding `.beam` file is a filesystem question
  outside this crate's mandate. The parser captures the declared
  list; a consumer cross-references against actual BEAMs.
- **`mod_callback` invocation modelling.** The crate carries the
  `{Module, StartArgs}` declaration; whether `Module:start/2`
  exists, what its arity is, and whether it returns `{ok, Pid}`
  vs. some other shape are static-analysis concerns the
  `rizer-hcr-safety` and `rizer-checker` consumers handle.
- **OTP-version compatibility.** A v0.1 `.app` resource parser
  accepts the union of property keys OTP 26 / 27 / 28 emit;
  per-OTP-version diff modelling is a separate axis.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002.
  No incremental-recomputation adapter at v0.1.
- **`.app` resource diff (`rizer-app-resource-diff`).** A
  `diff_apps(left: &App, right: &App) -> AppDiff` analogue
  to `rizer-beam-diff::diff_modules` is a view crate over
  this view crate. Per ADR 0010, that shape lives in its own
  focused crate (`rizer-app-resource-diff`), not here. The
  future crate has a clear responsibility and notional
  consumer profile (HCR-safety analysis, release comparison
  tooling); it is out of domain for this parser crate.

### Must build before ready

(None outstanding.)

`api_funs` now carries a typed `ApiSurface` newtype (shipped).
The structural intent -- a `[{Name, Arity}]` list naming a stable
external-call surface -- is captured; OTP provenance is documented
in Open question 2 below.

### Deferred (with engineering reason)

- **`runtime_dependencies` typed parsing.** The OTP-26+
  `runtime_dependencies` property is a list of `"AppName-X.Y"`
  strings naming minimum versions. v0.1 carries them as raw
  `String`s; typed parsing into `(Atom, SemVer)` pairs lands
  when a consumer needs the structured form. Engineering
  reason: SemVer comparison rules in this slot are OTP-specific
  (`erlang:check_app_versions/1` defines them); pulling that
  in deserves its own focused commit.
- **Constructed-input round-trip beyond OTP-shipped corpus.**
  v0.1 round-trips against the OTP-shipped `.app.src` corpus and
  hand-crafted fixtures; broad property-driven generation over
  every property combination earns its place when the OTP corpus
  exposes a parser bug we cannot reproduce by hand.

## Definition of done for v0.1

- `App`, `ModCallback`, `StartPhase` types with the documented
  fields.
- `from_term`, `from_source_bytes`, `render` functions
  implemented; total over their input shapes; `from_term` and
  `from_source_bytes` return `Result`, `render` returns `String`
  (rendering is total).
- `AppResourceError` with all six variants reachable via unit
  tests.
- Real-fixture corpus: committed `.app.src` fixtures under
  `crates/rizer-app-resource/tests/fixtures/`, each exercising
  a distinct shape:
  - `kernel.app.src` (the most-used application; large
    `modules` list; explicit `mod` callback).
  - `stdlib.app.src` (library application; no `mod`
    callback).
  - `sasl.app.src` (uses `start_phases`).
  - `runtime_tools.app.src` (small, recent).
  - `minimal_invalid.app.src` (hand-crafted; exercises
    `AppResourceError` variants the OTP corpus does not hit).
  - `rebar3_style.app.src` (synthetic; pins `Vsn::Vcs` via
    `{vsn, git}`).
  - `rebar3_cmd_vsn.app.src` (synthetic; pins `Vsn::Cmd`
    via `{vsn, {cmd, "git describe --tags --always"}}`).
    The remaining directive shapes -- `File`, `VcsTagged`
    -- are exercised by hand-built unit-test terms (no
    fixture earned: `{file, "..."}` is rare in published
    projects and `{git, short|long}` is well-covered by
    unit tests).
  Fixtures regenerate via `cargo xtask gen-app-resource-fixtures`
  copying from `~/github/erlang/otp/lib/*/src/*.app.src` against
  the `mise.toml`-pinned OTP toolchain.
- Round-trip property test: every fixture round-trips
  (`from_source_bytes(&render(from_source_bytes(bytes)?)?) ==
  from_source_bytes(bytes)`).
- Unit tests covering each typed property's "wrong shape"
  failure path.
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`.
  All five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are user-supplied `.app` / `.app.src` bytes from the
user's own toolchain. Same-access caveat applies: a user
analyzing their own application. The parser fails clean on
malformed input (returns `Err`, never panics) but does not
defend against adversarial input designed to exhaust resources
-- per ADR's trust model, that is out of scope.

## Performance budget

- Workload: per-`.app`-file. A typical OTP release has tens of
  applications; reading all of them at release-load time is
  the realistic upper bound. Each file is a few kilobytes.
- Budget: under 1 millisecond per `from_source_bytes` call on a
  typical-sized OTP application file (kernel, the largest
  shipped application, has ~120 modules and parses in well
  under that). Parsing is dominated by `rizer-erl-term` (which
  has its own performance budget).
- Benchmarks: not earned at v0.1. Same posture as the phase-6
  view crates: measurement comes when a consumer surfaces a
  workload the budget needs to be defended against.

## Test strategy

- **Unit tests.** Per-error-variant tests with hand-constructed
  invalid inputs; per-property "happy path" tests with minimal
  in-memory `App` values asserted against the parsed result.
- **Real fixtures.** Five committed `.app.src` files exercising
  the OTP corpus. Test asserts the parsed `App` value for each
  has the expected name, module count, dependency list, and
  presence/absence of `mod_callback` / `start_phases`.
- **Round-trip property tests.** For each real fixture and a
  proptest-generated `App` corpus: `from_source_bytes(&render(&
  app)?) == Ok(app)`. The `render` function's output is the
  consumer-facing source rendering; round-trip pins it.
- **No oracle.** Per ADR 0010 (view-crate inheritance criterion),
  this crate is a typed projection over `rizer-erl-term` /
  `rizer-etf` outputs, both of which carry their own oracles.
  Property tests + per-error unit tests + real-fixture corpus
  are the discipline.
- **No fuzz target.** Input space is bounded by `rizer-erl-term`
  (which fuzz-tests itself); structural validation here is
  a few-dozen-line property check.

## Runtime stance

Sans-io per ADR 0002. Pure data + pure parser. `Send + Sync +
'static` at the public surface. Std-only plus `rizer-symbols`,
`rizer-etf`, `rizer-erl-term`. No `unsafe`, no panics on user
input.

## Open questions

1. **`mod_callback` for kernel-style hot-loaded applications.**
   Some OTP applications declare `{mod, {kernel, []}}` referring
   to themselves; others reference a separate `_app` module.
   v0.1 carries the declaration verbatim; later analysis (in
   `rizer-hcr-safety` or a static checker) decides whether the
   referenced module exists.
2. **`api_funs` property provenance.** The property is absent from
   OTP-29's canonical property catalogue (`lib/kernel/doc/references/
   app.md` does not list it; no reference appears in `lib/tools/src/`
   including the xref files or `lib/kernel/src/application_controller.
   erl`; exhaustive grep of the OTP-29 tree returns nothing). The
   `xref_parser.erl` file cited in the original scope doc does not
   exist in OTP-29. The property may have been introduced in a
   post-29 OTP commit, may originate from a non-OTP ecosystem tool,
   or may be a draft feature not yet merged. `ApiSurface` preserves
   the structural shape faithfully; the semantic contract remains
   unresolved until an upstream OTP commit or RFC surfaces. Cite:
   OTP-29.0 at `~/github/erlang/otp/`, branch `OTP-29.0`.
3. **Round-trip stability of comments and whitespace.** The
   `render` function emits canonical output; it does not
   preserve source comments or original whitespace. A
   formatter-friendly `render_with_layout` lands when an LSP-
   shaped consumer asks. v0.1's round-trip property is
   semantic, not byte-for-byte.

## Notes on design choices

Three load-bearing decisions:

- **Two entry points (`from_term`, `from_source_bytes`).**
  Mirrors the rizer-appup / rizer-relup convention. Source-bytes
  path is the typical case (`.app` files are text); the term
  path serves consumers who already have the value as ETF
  (e.g. extracted from a `.tar.gz` release archive by
  `rizer-release`). Sharing the typed-projection logic between
  the two paths means consumers get the same `App` value
  regardless of input shape.
- **`other: Vec<(Atom, Term)>` for unrecognized properties.**
  OTP applications ship vendor-specific properties (`licenses`,
  `links`, third-party keys) that aren't in the canonical list.
  Carrying them as a typed catch-all preserves the source
  faithfully without requiring the v0.1 surface to enumerate
  every key OTP itself emits. Round-trip works regardless of
  which keys the parser knows by name.
- **`render` returns `String`, not `Result`.** Rendering is
  total over a valid `App`. A consumer constructing an `App`
  via the typed-field constructor cannot produce one that
  fails to render (atom quoting via `rizer_symbols::push_atom_name`
  handles every atom shape). If round-trip parsing of the
  rendered output fails, that is a parser bug, not a renderer
  bug.
