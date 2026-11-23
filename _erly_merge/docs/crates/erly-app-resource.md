# erly-app-resource

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; depends on `erly-symbols`,
`erly-etf`, and `erly-erl-term`)

## What this crate is

A view over the typed term shape of an Erlang `.app` (and
`.app.src`) resource file: the single `{application, AppName,
Properties}` 3-tuple every OTP application carries, enumerating
the application's modules, registered names, dependencies, and
runtime-mod callback. Input is a `erly_etf::Term` (when the value
already lives as ETF in a release tarball or is constructed
in-memory) or raw source bytes (the typical case: `.app` files
ship as text). Output is a typed `App` value with each property
modelled as a typed field on a `pub struct`.

The crate decides nothing about whether the application is
*runnable*, whether its declared `applications` dependencies are
*satisfiable*, or whether the listed modules *exist* on disk; it
surfaces the *shape* of the resource file, normalised once so
callers do not redo the per-property sifting work. Stewardship
matches the other phase-6 view crates (`erly-appup`, `erly-
relup`, `erly-release`).

This is the first crate of phase 7.5 (focused-toolbox follow-on).
It serves the standard tool-builder
test: a developer writing a release-graph linter, a dependency
auditor, or an LSP completion provider for `applications` lists
will reach for this crate without prompting from erly.

Reference: `lib/kernel/doc/references/app.md` (the canonical
property catalogue, regenerable via `mise current`),
`lib/sasl/src/systools_make.erl::parse_application/3` (OTP's
reference validator, dispatches to `check_item/2` for the
load-bearing per-property semantics on what counts as a
well-formed `.app` resource), `lib/kernel/src/application.erl`
(the public-facing API: `application:get_key/2`, `application:
get_all_key/1`).

This crate is **not** a wire-format or protocol crate; ADR 0008's
differential-oracle discipline applies via the view-crate
inheritance pattern of ADR 0010. The `from_term` and `from_source_bytes`
entry points are exercised by real-fixture round-trip plus
property tests; oracle coverage is inherited from `erly-erl-term`
(source-bytes path) and `erly-etf` (term path).

## Scope

A single crate exposing a typed `App` value, typed property
types, two entry points (`from_term` consuming an `erly_etf::Term`
and `from_source_bytes` accepting raw bytes), and a typed
`AppResourceError` for malformed input.

### Input shape

```text
pub fn from_term(term: erly_etf::Term) -> Result<App, AppResourceError>;
pub fn from_source_bytes(bytes: &[u8]) -> Result<App, AppResourceError>;
```

`from_term` accepts the canonical 3-tuple `{application, Name,
Properties}` shape; foreign shapes return
`AppResourceError::NotApplicationTuple`. It takes the term by
value so the property values it keeps -- `env`, `start_phases`
args, the `mod` callback args, and everything landing in
`App::other` are arbitrary user terms -- are moved out rather
than deep-copied. Callers who need the input term afterwards
clone before calling; the contract matches
`erly_erl_ast::parse_forms`.

`from_source_bytes` parses raw `.app` or `.app.src` source bytes
via `erly_erl_term::parse_term` and routes the resulting term
through `from_term`. Source-level parse failures surface as
`AppResourceError::SourceParse { source: erly_erl_term::ParseError }`
carrying the underlying parser's typed diagnostic.

Recognized duplicate properties follow OTP's left-to-right
`lists:keyfind` semantics: the first occurrence supplies the typed
field and later occurrences are ignored. Unrecognized properties,
including duplicate vendor keys, remain in `App::other` in source
order.

### Output shape

```text
pub struct App {
    pub name: erly_symbols::Atom,

    /// Free-form description text. Present in well-formed app
    /// resources but not required by the parser; missing entries
    /// surface as `None`.
    pub description: Option<String>,

    /// The application `id` property. OTP defines this as a
    /// free-form charlist.
    pub id: Option<String>,

    /// Application version. Mix-style `.app.src` files use a
    /// literal string (often `"%VSN%"` pre-substitution);
    /// rebar3 ecosystem files use directive shapes that rebar3
    /// resolves at build time. See [`Vsn`].
    pub vsn: Option<Vsn>,

    /// Modules the application owns. Order is preserved from
    /// the source. Duplicate detection is *not* performed at
    /// parse time; callers checking for duplicates run their
    /// own pass over `modules`.
    pub modules: Vec<erly_symbols::Atom>,

    /// Globally registered names the application's processes
    /// expect to claim. Used by the release_handler to detect
    /// name collisions across applications.
    pub registered: Vec<erly_symbols::Atom>,

    /// Other applications this application depends on at start
    /// time. Order is preserved (start order matters for
    /// release_handler).
    pub applications: Vec<erly_symbols::Atom>,

    /// Applications this application optionally depends on.
    /// Started if available; no error if missing. OTP-26+.
    pub optional_applications: Vec<erly_symbols::Atom>,

    /// Application environment as a key/value list. Values are
    /// arbitrary terms; the parser carries them through as
    /// `erly_etf::Term` rather than imposing a typed shape.
    pub env: Vec<(erly_symbols::Atom, erly_etf::Term)>,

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
    pub included_applications: Vec<erly_symbols::Atom>,

    /// Maximum number of processes the application is allowed
    /// to have. OTP spec: `pos_integer | infinity`.
    /// Note: OTP documents `maxP` as "Deprecated - is ignored".
    pub max_p: Option<MaxLimit>,

    /// Maximum time, in milliseconds, that the application is
    /// allowed to run. After the specified time the application
    /// terminates automatically. (Not a restart-intensity window;
    /// distinct from `maxR`.) OTP spec: `pos_integer | infinity`.
    pub max_t: Option<MaxLimit>,

    /// OTP-26+ `runtime_dependencies` property: a list of
    /// `"AppName-X.Y"` strings, each naming a runtime
    /// dependency at a minimum-version level. The strings are
    /// surfaced verbatim from the source; typed parsing into
    /// (AppName, Version) pairs is deferred.
    pub runtime_dependencies: Vec<String>,

    /// All other properties not pulled into a typed field. Keys
    /// are atoms, values are arbitrary `erly_etf::Term` values.
    /// Order is preserved from the source. Vendor-specific keys
    /// (e.g. `{licenses, [...]}`, `{links, [...]}`) flow here.
    pub other: Vec<(erly_symbols::Atom, erly_etf::Term)>,
}

/// OTP `pos_integer | infinity` shape used by `max_p` and `max_t`.
pub enum MaxLimit {
    /// A positive integer limit.
    Limit(u64),
    /// The atom `infinity`.
    Infinity,
}

pub struct ModCallback {
    pub module: erly_symbols::Atom,
    /// Start argument passed to `Mod:start/2`. OTP passes the
    /// second tuple element as a single `term()`
    /// (`application_master.erl:297-299`); not a list.
    pub args: erly_etf::Term,
}

pub struct StartPhase {
    pub phase: erly_symbols::Atom,
    /// Phase argument passed to `Mod:start_phase/3`. OTP passes
    /// this as a single `term()` (`application_starter.erl:100-104`);
    /// not a list.
    pub args: erly_etf::Term,
}

/// Application `vsn` slot. Mix-style files use [`Vsn::Literal`];
/// rebar3 ecosystem files use directive shapes that rebar3
/// resolves at build time (bare VCS atom, `{cmd, ...}`,
/// `{file, ...}`, `{VCS, Args}`).
pub enum Vsn {
    Literal(String),
    /// Bare VCS atom (`git`, `hg`, `semver`, ...).
    Vcs(erly_symbols::Atom),
    /// `{cmd, ShellCommand}`: rebar3 runs the command at build time.
    Cmd(String),
    /// `{file, FileName}`: rebar3 reads the file at build time.
    File(String),
    /// `{VCS, Args}`: arbitrary VCS resource directive
    /// (e.g. `{git, short}`, `{git, long}`).
    VcsTagged { vcs: erly_symbols::Atom, args: erly_etf::Term },
}
```

### Error type

```text
pub use erly_etf::TermDescription;

pub enum AppResourceError {
    /// The top-level term is not the canonical 3-tuple
    /// `{application, Name, Properties}`.
    NotApplicationTuple { got: TermDescription },

    /// The application name slot is not an atom.
    NameNotAtom { got: TermDescription },

    /// The properties slot is not a proper list.
    PropertiesNotList { got: TermDescription },

    /// A property entry is not a `{Key, Value}` 2-tuple.
    PropertyNotKeyValue { got: TermDescription },

    /// A typed property's value has the wrong shape (e.g.
    /// `modules` is not a list of atoms, `vsn` is not a string).
    PropertyValueShape {
        property: &'static str,
        detail: &'static str,
        got: TermDescription,
    },

    /// Source-level parse error from `erly-erl-term`.
    SourceParse {
        #[source]
        source: erly_erl_term::ParseError,
    },
}
```

`AppResourceError` implements `std::error::Error` and `Display`.
`SourceParse` carries the typed `erly_erl_term::ParseError` as its
`#[source]`, so the source chain stays intact (callers can downcast)
and line/column information is preserved rather than flattened to a
string. That type is re-exported at the crate root as
`pub use erly_erl_term::ParseError as ErlTermParseError;`, so callers
can name it without adding `erly-erl-term` as a direct dependency. It
is aliased rather than re-exported under its own name, following
`erly-project-lock`: a bare `ParseError` at this root would read as
"the .app resource failed to parse", when what failed is the Erlang
term syntax underneath it.

The crate root also re-exports `erly_etf::Term` and
`erly_symbols::Atom`: `from_term` takes a `Term`, `ModCallback::args`
carries one, and `App::modules` (and every other name in the resource)
is an `Atom`. Same reasoning -- a caller is handed them by this crate
and should not need a second dependency to spell them.

### Pretty-printer and packed ETF conversion

```text
pub fn render(app: &App) -> String;
impl App {
    pub fn to_packed_term(&self) -> erly_etf::Term;
}
```

Renders an `App` back to canonical `.app` source text. Round-trip
is a property-test invariant: `from_source_bytes(&render(&app)) ==
Ok(app.clone())`. Atom quoting follows `erly_symbols::push_atom_name`.

`App::to_packed_term` constructs the normalized
`{application, Name, Properties}` ETF `Term` expected by OTP's
`application_controller` and `systools_make:pack_app/1`, populating
default `""` / `infinity` values for omitted scalar keys and preserving
`start_phases`, `mod`, `runtime_dependencies`, and vendor keys in
`App::other`.

## Out of scope

### Out of domain

- **Validating `applications` dependencies.** Whether each
  declared dependency exists on the build path / install is a
  release-shape question, not a per-application-resource one.
  Lives in `erly-release` (which walks the full release graph)
  or `erly-project` (project-level dependency analysis).
- **Module-existence checking.** Whether each atom in `modules`
  has a corresponding `.beam` file is a filesystem question
  outside this crate's mandate. The parser captures the declared
  list; a caller cross-references against actual BEAMs.
- **`mod_callback` invocation modelling.** The crate carries the
  `{Module, StartArgs}` declaration; whether `Module:start/2`
  exists, what its arity is, and whether it returns `{ok, Pid}`
  vs. some other shape are static-analysis concerns for
  higher-tier tooling.
- **OTP-version compatibility.** A v0.1 `.app` resource parser
  accepts the union of property keys OTP 26 / 27 / 28 emit;
  per-OTP-version diff modelling is a separate axis.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002.
  No incremental-recomputation adapter at v0.1.
- **`.app` resource diff (`erly-app-resource-diff`).** A
  `diff_apps(left: &App, right: &App) -> AppDiff` analogue
  to `erly-beam-diff::diff_modules` is a view crate over
  this view crate. Per ADR 0010, that shape lives in its own
  focused crate (`erly-app-resource-diff`), not here. The
  future crate has a clear responsibility and notional
  tool-builder profile (HCR-safety analysis, release comparison
  tooling); it is out of domain for this parser crate.
- **`runtime_dependencies` version comparison.** OTP's version
  ordering rules (`system_information:meets_min_req/2` plus
  the general-purpose `gp_meets_min_req/2` in
  `lib/runtime_tools/src/system_information.erl`) are
  non-trivial and have their own documented scheme (see
  `system/doc/system_principles/versions.md`). Comparison logic
  is a separate concern from parsing the `.app` resource and
  belongs in a version-comparison utility, not here.

### Known gaps

- **`runtime_dependencies` typed parsing.** The OTP-26+
  `runtime_dependencies` property is a list of `"AppName-X.Y"`
  strings naming minimum versions. v0.1 carries them as raw
  `String`s; typed splitting into `(Atom, version-string)` pairs
  is in-domain (a dependency auditor reaching for this crate
  would expect the structured form) and has no engineering
  blocker. The split convention is `atom_to_list(App) ++ "-" ++
  version_to_list(Vsn)` per `system_information:mk_app_vsn_str/2`
  in `lib/runtime_tools/src/system_information.erl`; the
  application name is everything before the first hyphen.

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
  `crates/erly-app-resource/tests/fixtures/`, each exercising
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
  - `full_properties.app.src` (synthetic; exercises all
    typed optional fields together: `start_phases`, `mod`,
    `included_applications`, `env`, `registered`).
    The remaining directive shapes (`File`, `VcsTagged`)
    are exercised by hand-built unit-test terms (no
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
  under that). Parsing is dominated by `erly-erl-term` (which
  has its own performance budget).
- Benchmarks: not measured at v0.1. The budget above is a
  cold-path estimate from the parser's structure (single pass
  over `erly-erl-term` output), not a benchmarked figure. Same
  posture as the phase-6 view crates.

## Test strategy

- **Unit tests.** Per-error-variant tests with hand-constructed
  invalid inputs; per-property "happy path" tests with minimal
  in-memory `App` values asserted against the parsed result.
- **Real fixtures.** Eight committed `.app.src` files exercising
  the OTP corpus. Test asserts the parsed `App` value for each
  has the expected name, module count, dependency list, and
  presence/absence of `mod_callback` / `start_phases`.
- **Round-trip property tests.** For each real fixture and a
  proptest-generated `App` corpus: `from_source_bytes(&render(&
  app)?) == Ok(app)`. The `render` function's output is the
  caller-facing source rendering; round-trip pins it.
- **No oracle.** Per ADR 0010 (view-crate inheritance criterion),
  this crate is a typed projection over `erly-erl-term` /
  `erly-etf` outputs, both of which carry their own oracles.
  Property tests + per-error unit tests + real-fixture corpus
  are the discipline.
- **No fuzz target.** Input space is bounded by `erly-erl-term`
  (which fuzz-tests itself); structural validation here is
  a few-dozen-line property check.

## Runtime stance

Sans-io per ADR 0002. Pure data + pure parser. `Send + Sync +
'static` at the public surface. Std-only plus `erly-symbols`,
`erly-etf`, `erly-erl-term`. No `unsafe`, no panics on user
input.

## Open questions

1. **`mod_callback` for kernel-style hot-loaded applications.**
   Some OTP applications declare `{mod, {kernel, []}}` referring
   to themselves; others reference a separate `_app` module.
   v0.1 carries the declaration verbatim; later static analysis
   in higher-tier tooling decides whether the referenced module
   exists.
2. **Round-trip stability of comments and whitespace.** The
   `render` function emits canonical output; it does not
   preserve source comments or original whitespace. A
   formatter-friendly `render_with_layout` is speculative
   ergonomics (a second renderer layered on the complete
   surface); it waits for a tool builder whose layout
   requirements anchor the shape. v0.1's round-trip property is
   semantic, not byte-for-byte.

## Notes on design choices

Three load-bearing decisions:

- **Two entry points (`from_term`, `from_source_bytes`).**
  Mirrors the erly-appup / erly-relup convention. Source-bytes
  path is the typical case (`.app` files are text); the term
  path serves callers who already have the value as ETF
  (e.g. extracted from a `.tar.gz` release archive by
  `erly-release`). Sharing the typed-projection logic between
  the two paths means callers get the same `App` value
  regardless of input shape.
- **`other: Vec<(Atom, Term)>` for unrecognized properties.**
  OTP applications ship vendor-specific properties (`licenses`,
  `links`, third-party keys) that aren't in the canonical list.
  Carrying them as a typed catch-all preserves the source
  faithfully without requiring the v0.1 surface to enumerate
  every key OTP itself emits. Round-trip works regardless of
  which keys the parser knows by name.
- **`render` returns `String`, not `Result`.** Rendering is
  total over a valid `App`. A caller constructing an `App`
  via the typed-field constructor cannot produce one that
  fails to render (atom quoting via `erly_symbols::push_atom_name`
  handles every atom shape). For ETF-only terms carried through
  `other` that Erlang source cannot represent faithfully (maps,
  pids, and BigInt values that source syntax reparses as
  `SmallInteger` or `Integer`, plus non-canonical BigInt digit
  vectors), the renderer emits an invalid placeholder so
  reparsing fails loud instead of materialising a different
  `Term`. For source-representable values, a reparse failure is
  a parser bug.
- **`api_funs` rides through `App.other` until OTP provenance
  surfaces.** No OTP-29 source defines `api_funs` as a canonical
  property (absent from `lib/kernel/doc/references/app.md`,
  `lib/kernel/src/`, `lib/tools/src/`, and from rebar3/relx). An
  `api_funs` key in a real `.app` file round-trips via `App.other`
  (the wildcard parse arm routes it there; the renderer's `other`
  path emits it). If a citable OTP source surfaces, add the typed
  shape then.
