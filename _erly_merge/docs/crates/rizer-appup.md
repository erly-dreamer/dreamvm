# rizer-appup

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; depends on `rizer-symbols` and
`rizer-etf`)

## What this crate is

A view over the typed term shape of an Erlang `.appup` file: a
single `{Vsn, [{UpFromVsn, Instructions}, ...], [{DownToVsn,
Instructions}, ...]}` term enumerating the high-level and
low-level upgrade and downgrade instructions OTP's
`release_handler` understands. Input is a `rizer_etf::Term`
(typically read from a `.appup` source file via OTP's
`file:consult/1` and re-encoded as ETF for our consumption);
output is a typed `Appup` value with each instruction modelled
as a sum-type variant. The crate decides nothing about whether
the instructions are *applicable* to a given module pair, *safe*
under a given runtime, or *compatible* with the module graph;
it surfaces the *shape* of the upgrade plan, normalised once so
consumers do not redo the per-instruction sifting work.

This is the fourth crate of phase 6 (HCR safety primitives). The
forcing function is `rizer-hcr-safety` (phase 7), which consumes
an `Appup` (intent: "what does the developer want to happen
during this upgrade?") alongside a `ModuleDiff` and a `SpecDiff`
(actual: "what changed at the binary surface and the signature
surface?") and arbitrates the gap between intent and reality.
`rizer-appup` answers "what did the developer write down?";
`rizer-relup` (next) answers the analogous question for compiled
release upgrade scripts.

Reference: `lib/sasl/doc/references/appup.md` (the canonical
syntax description -- regenerable via `mise current`),
`lib/sasl/src/systools_relup.erl::appup_search_for_version/2`
(OTP's reference matcher for the binary-regex `UpFromVsn` /
`DownToVsn` shape), `lib/sasl/src/release_handler.erl` and
`lib/sasl/src/release_handler_1.erl` (the runtime that interprets
the instructions). Where the doc and the source disagree, the
source wins; the matcher's regex semantics are the load-bearing
detail and live in the source.

Nothing in this crate is wire-format; ADR 0008's differential-
oracle discipline applies via fixture round-trip rather than
encode/decode pinning. Real-fixture corpus is OTP-shipped
`.appup.src` files (every OTP application under
`~/github/erlang/otp/lib/*/src/*.appup.src` ships one) plus
hand-crafted fixtures exercising every instruction variant
(OTP's own appups exercise only `restart_new_emulator`).

## Scope

A single crate exposing a typed `Appup` value, per-variant
instruction types, a `from_term` entry point that accepts
`&rizer_etf::Term`, a pretty-printer that emits source-level
Erlang, and a typed `AppupError` for malformed input.

### Input shape

```text
pub fn from_term(term: &rizer_etf::Term) -> Result<Appup, AppupError>;
```

`from_term` is the **only** entry point at v0.1. The `.appup`
file is Erlang source text consumed by `file:consult/1`; rizer
does not yet ship a generic Erlang-term-source-text parser, so
the source-bytes-to-term step lives outside this crate at v0.1.
Consumers wanting end-to-end parsing today either (a) shell out
to OTP's `file:consult` and re-encode as ETF, or (b) capture the
.appup term once at build time and keep the ETF blob as a build
artifact.

A `from_source_bytes(&[u8]) -> Result<Appup, AppupError>` entry
lands in a follow-on release once the foundation
`rizer-erl-term` crate (the shared term-source parser, future
layer 2) ships. See Open question 1.

### Output shape

```text
pub struct Appup {
    pub current_vsn: Version,
    pub upgrades: Vec<VersionedInstructions>,
    pub downgrades: Vec<VersionedInstructions>,
}

pub struct VersionedInstructions {
    pub from_or_to: VersionMatch,
    pub instructions: Vec<Instruction>,
}

pub enum VersionMatch {
    Exact(Version),
    Regex(VersionRegex),
}

pub struct Version(pub String);          // OTP says string()
pub struct VersionRegex(pub Vec<u8>);    // OTP says binary()
```

`upgrades` and `downgrades` preserve source order (instead of
keying by version) because OTP's `appup_search_for_version/2`
walks the list **in source order** and stops at the first match.
A consumer reordering the list would change the matcher's
behaviour for two overlapping regex entries; we preserve order
to stay faithful to OTP's semantics. `BTreeMap` would lose this.

`VersionRegex` carries raw bytes (OTP says `binary()`); the
canonical interpretation is "compile against the OTP `re`
module's PCRE syntax." rizer-appup does not execute the regex --
it surfaces the bytes faithfully and leaves matcher choice to
consumers (most will reach for `regex` or `pcre2`).

`Instruction` enumerates every documented variant. Categories
follow the appup doc:

```text
pub enum Instruction {
    // High-level (release_handler high-level forms)
    Update(UpdateInstruction),
    LoadModule(LoadModuleInstruction),
    AddModule(AddModuleInstruction),
    DeleteModule(DeleteModuleInstruction),
    AddApplication(AddApplicationInstruction),
    RemoveApplication { application: Atom },
    RestartApplication { application: Atom },

    // Low-level (post-systools-translation forms; release_handler-1 forms)
    LoadObjectCode { application: Atom, vsn: Version, modules: Vec<Atom> },
    PointOfNoReturn,
    Load(LoadLowInstruction),
    Remove(RemoveLowInstruction),
    Purge(Vec<Atom>),
    Suspend(Vec<SuspendTarget>),
    Resume(Vec<Atom>),
    CodeChange { mode: CodeChangeMode, targets: Vec<(Atom, rizer_etf::Term)> },
    Stop(Vec<Atom>),
    Start(Vec<Atom>),
    SyncNodes { id: rizer_etf::Term, nodes: SyncNodesSource },
    Apply { module: Atom, function: Atom, args: Vec<rizer_etf::Term> },
    RestartNewEmulator,
    RestartEmulator,
}

pub struct UpdateInstruction {
    pub module: Atom,
    pub mod_type: ModType,         // default: dynamic
    pub timeout: SuspendTimeout,   // default: Default
    pub change: Change,            // default: Soft
    pub pre_purge: PurgeKind,      // default: BrutalPurge
    pub post_purge: PurgeKind,     // default: BrutalPurge
    pub dep_modules: Vec<Atom>,    // default: []
    pub supervisor: bool,          // {update, Mod, supervisor} flag
}

pub struct LoadModuleInstruction {
    pub module: Atom,
    pub pre_purge: PurgeKind,      // default: BrutalPurge
    pub post_purge: PurgeKind,
    pub dep_modules: Vec<Atom>,
}

pub struct AddModuleInstruction {
    pub module: Atom,
    pub dep_modules: Vec<Atom>,
}

pub struct DeleteModuleInstruction {
    pub module: Atom,
    pub dep_modules: Vec<Atom>,
}

pub struct AddApplicationInstruction {
    pub application: Atom,
    pub start_type: ApplicationStartType,  // default: Permanent
}

pub enum ApplicationStartType { Permanent, Transient, Temporary, Load, None }

pub enum ModType { Static, Dynamic }
pub enum SuspendTimeout { Default, Infinity, Millis(u64) }
pub enum Change { Soft, Advanced(rizer_etf::Term) }  // {advanced, Extra}
pub enum PurgeKind { SoftPurge, BrutalPurge }
pub enum CodeChangeMode { Up, Down }

pub struct LoadLowInstruction { pub module: Atom, pub pre_purge: PurgeKind, pub post_purge: PurgeKind }
pub struct RemoveLowInstruction { pub module: Atom, pub pre_purge: PurgeKind, pub post_purge: PurgeKind }

pub enum SuspendTarget {
    Module(Atom),
    WithTimeout { module: Atom, timeout: SuspendTimeout },
}

pub enum SyncNodesSource {
    Explicit(Vec<Atom>),
    Mfa { module: Atom, function: Atom, args: Vec<rizer_etf::Term> },
}
```

The defaults in the comments (`default: dynamic`, `default:
BrutalPurge`, etc.) follow the appup doc verbatim. `from_term`
materialises defaults during parsing -- the consumer always sees
a fully-populated `UpdateInstruction`, never a "this field is
Default and you have to know what that means" sentinel.

`PointOfNoReturn`, `RestartNewEmulator`, `RestartEmulator` are
bare atoms in the appup source (not tuples); the variants take
no fields.

### Pretty-printer

```text
pub fn print_appup(appup: &Appup) -> String;
pub fn print_instruction(instr: &Instruction) -> String;
```

Output is source-level Erlang (the same shape OTP's
`file:consult` would parse back). ASCII; no smart quotes, no
em-dashes. Atoms quoted per `erl_scan` rules (rizer-spec
already settled the atom-quoting policy; we reuse). Defaulted
fields are rendered using the **shortest equivalent surface
form** when emitting (e.g. an `UpdateInstruction` with all
fields at default round-trips as `{update, foo}` not `{update,
foo, dynamic, default, soft, brutal_purge, brutal_purge, []}`).

The structural-equivalence-after-re-parse property -- not byte-
for-byte equality with OTP's hypothetical pretty-printer (OTP
has none for appups; they are typically hand-edited) -- is the
testable contract. The print-then-`from_term` round trip
produces an equal `Appup`.

### `AppupError`

```text
pub enum AppupError {
    MalformedToplevel { detail: ToplevelDetail },
    MalformedVersionMatch { side: VersionSide, detail: String },
    UnknownInstructionTag { tag: String },
    UnsupportedInstructionShape { tag: String, expected_arity: u8, actual_arity: u8 },
    BadInstructionField { tag: &'static str, field: &'static str, detail: String },
    EtfShapeMismatch { expected: &'static str, found: &'static str },
}

pub enum VersionSide { Up, Down }

pub enum ToplevelDetail {
    NotATuple,
    BadArity { actual_arity: u8 },
    CurrentVsnNotString,
    UpgradesNotList,
    DowngradesNotList,
}
```

Errors carry **no `Anno`** -- unlike `rizer-spec`, `.appup` source
text never reaches this crate. The Term we receive has no source
positions; consumers that want positional diagnostics carry them
in a parallel structure (out of scope here; lands when
`rizer-erl-term` does).

`UnknownInstructionTag` covers a tag we do not recognise (e.g. a
future OTP extension). It is a `Result::Err`, not a panic;
consumers can choose to skip-and-continue, log, or fail hard.
`UnsupportedInstructionShape` covers a known tag with the wrong
arity (e.g. a four-tuple `{update, ...}` that does not match any
of the seven documented arities).

`BadInstructionField` is the per-field validation error
(`PrePurge` not a recognised atom, `Timeout` not a positive
integer / `default` / `infinity`, etc.). The `detail` string is
human-readable; the fixed `tag` and `field` strings let
consumers pattern-match programmatically.

## Out of scope

### Out of domain

- **Cross-application validation.** Whether `{update, foo,
  ...}` references a module that exists in the application's
  module list, or whether the listed `DepMods` are real, is the
  job of an analyzer that has both the appup and the application
  graph. `rizer-hcr-safety` consumes both. This crate sees the
  appup in isolation and surfaces only intra-term shape errors.
- **Applicability checking.** Whether the appup's instructions
  are *appropriate* for the actual diff between two compiled
  modules (e.g. an `update` with `Change = soft` against a
  module that needs `code_change/3`) is policy. Lives in
  `rizer-hcr-safety`.
- **Regex matching against version strings.** Surfacing the
  regex bytes is in scope; executing them against a candidate
  version is the consumer's call. Different consumers pick
  different regex engines (`regex` vs `pcre2` vs OTP's `re`);
  baking one in here is presumptuous.
- **Generating an appup from a module diff.** A `rizer-appup-
  synth` crate (anticipated, not on the roadmap) would suggest
  appup instructions given a `ModuleDiff`. Different shape;
  not this crate.
- **Translating high-level to low-level instructions.** OTP's
  `systools_make` does this when generating a relup; we surface
  the appup as written. `rizer-relup` (next) consumes already-
  translated low-level instructions. The translation itself is
  policy and lives in a `systools`-equivalent crate if one ever
  earns its place.
- **`.appup.src` template substitution.** Files like
  `kernel.appup.src` carry a `"%VSN%"` placeholder substituted
  at build time. v0.1 expects a fully-substituted `.appup`
  term; the templating step is build-system territory (rebar3,
  the OTP makefile). Surfacing `%VSN%` as a parse error
  (`Version` is "%VSN%") is acceptable -- we faithfully
  represent what we received.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002. A
  `rizer-appup-salsa` adapter is a focused sibling crate that
  ships when its scope doc is nailed down and a consumer wants
  one.

### Deferred (with engineering reason)

- **End-to-end source-bytes parsing.** Tool-builder test: a
  consumer hands rizer-appup the bytes of an `.appup` file and
  expects a typed `Appup`. Engineering reason: requires an
  Erlang term-source-text parser (Erlang-without-functions,
  the subset `file:consult/1` accepts). The right place is a
  shared layer-2 crate `rizer-erl-term` that also serves
  `rizer-relup`, `rizer-release` (.rel files), and the
  anticipated `rizer-app-resource` (.app files). Lands once
  `rizer-erl-term` ships. v0.1 surfaces `from_term` only.
- **Pretty-printer comment preservation.** Tool-builder test:
  a developer's `%% upgrade from 1.2.3` comment survives a
  round-trip. Engineering reason: comments live in source
  syntax; ETF terms have none. Comment-preserving round trips
  belong in a future `rizer-erl-term`-based parser that emits
  a CST. Not v0.1.
- **Regex-engine integration.** Tool-builder test: a consumer
  asks "does this version match this VersionRegex?" via a
  built-in helper. Engineering reason: see Out of domain;
  picking a regex engine is presumptuous, and the OTP `re`
  PCRE flavour is not 100% PCRE-compatible (Erlang's `re`
  binds to a forked PCRE). If a consumer surfaces a real
  matching need, a `rizer-appup-match` adapter crate is the
  right shape.
- **OTP-version-bump real fixtures.** Tool-builder test: an
  appup whose top-level `Vsn` differs across OTP versions.
  Engineering reason: same constraint as `rizer-beam-diff` --
  the workspace pins a single OTP toolchain in `mise.toml`,
  and multi-version fixture regeneration is the open
  workspace-wide question. v0.1 ships single-toolchain
  fixtures; multi-toolchain coverage follows whatever the
  workspace settles on.

## Definition of done for v0.1

- `from_term` implemented; total over the documented term
  shape (six-or-seven-tuple, 6 high-level + 14 low-level
  instruction tags). Unsupported tags surface as
  `AppupError::UnknownInstructionTag`.
- All `AppupError` variants reachable; each has a unit test
  triggering it on a constructed input.
- Round-trip property: for every `Instruction` variant,
  `from_term(to_term(instr)) == Ok(original)` -- the parser is
  inverse to a typed-to-Term builder used by the proptest.
  The full pretty-printer round-trip
  (`from_term(parse-of-print(instr)) == original`) requires a
  real Erlang-source-text parser to consume our printed output
  and is deferred until `rizer-erl-term` lands. Until
  then, `print_instruction` is exercised by per-variant unit
  tests asserting the printed form is structurally what we
  expect.
- Real-fixture corpus: at minimum
  - the four OTP-shipped `*.appup.src` files most representative
    of the corpus (kernel, stdlib, sasl, plus one of asn1 /
    common_test / ssh -- whichever exercises a non-`restart_new_emulator`
    instruction; if none do at the pinned OTP version, document
    that in the fixture README and ship the four restart-only
    files anyway, with hand-written extras for non-restart
    coverage),
  - hand-crafted fixtures covering every `Instruction` variant
    OTP's own appups do not exercise (`update`, `load_module`,
    `add_module`, `delete_module`, `add_application`,
    `remove_application`, `restart_application`, the full set
    of low-level instructions, `point_of_no_return`,
    `restart_emulator`),
  committed under
  `crates/rizer-appup/tests/fixtures/`. Fixtures regenerate via
  `cargo xtask gen-appup-fixtures`, which runs an Erlang
  escript that calls `file:consult/1` on each `.appup` source
  file and emits the resulting term as ETF (the same fixture
  shape `rizer-spec` uses).
- Unit tests for hand-constructed terms covering every
  high-level and low-level instruction variant.
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`. All
  five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are `rizer_etf::Term` from `rizer-etf`, which inherits
its trust model from the source (typically OTP's `file:consult`
output re-encoded as ETF, or a programmatically-constructed
term). No new trust boundary is crossed here. Malformed terms
surface as `AppupError`, not panics. Same-access caveat: a user
parsing their own appups.

## Performance budget

- Workload: per-appup. Appups are tiny: even OTP's most verbose
  `kernel.appup` (~120 entries) is well under a kilobyte of
  ETF. Hand-written appups for production apps typically have
  fewer than 50 instructions across all version branches.
- Budget: under 100 microseconds per appup on a warm cache.
  `from_term` walks the term once and constructs flat owned
  values; that is `O(n)` in the term node count.
- Benchmarks: not earned. The crate is not in any hot loop;
  consumers parse one appup per application per analysis pass.
  If a future incremental analyzer surfaces a perf concern,
  reconsider.

## Test strategy

- **Unit tests.** Hand-construct `Term` values for each
  instruction tag (and for each form variant of `update` --
  there are seven arities of the high-level form); assert the
  produced `Instruction` shape. Hand-construct malformed terms
  for each `AppupError` variant; assert the specific error
  fires. ASCII fixtures.
- **Real-fixture round-trip.** Decode committed `.appup`
  fixtures (regenerated via `cargo xtask gen-appup-fixtures`)
  to `Appup`; pretty-print; re-feed through `from_term`; assert
  structural equality. The oracle file format is the same as
  `rizer-spec`'s -- a TOML index naming the fixture path and the
  expected structural digest.
- **Property tests.** A `proptest` generator over `Instruction`
  shapes; assert `from_term(to_term(instr)) == Ok(original)` --
  parser is inverse to the typed-to-Term builder. The full
  print-then-parse round trip cannot be tested at v0.1 because
  rizer has no Erlang-source-text parser; that leg lands
  alongside `rizer-erl-term`. Constraints: no `Term::Map`
  inside `Apply.args` for v0.1 (deterministic key ordering
  through ETF round-trip is `rizer-etf`'s problem; we just
  verify our slice is faithful for the shapes appups commonly
  carry -- atoms, integers, lists, tuples, binaries).
- **No fuzz target.** Input space is bounded by `rizer-etf`'s
  `Term`, which already has fuzz coverage at its layer. Adding
  one here would re-test the same surface.

## Runtime stance

Sans-io per ADR 0002. Pure data + parser + pretty-printer.
`Send + Sync + 'static` at the public surface. Std-only plus
`rizer-symbols` and `rizer-etf`. No `unsafe`, no panics on user
input.

## Open questions

1. **`rizer-erl-term` foundation crate.** v0.1 ships
   `from_term`-only because rizer has no Erlang term-source
   parser. The foundation case for `rizer-erl-term` (a
   shared layer-2 parser of the `file:consult/1`-acceptable
   subset of Erlang source) earns its place when the third
   in-phase consumer (this crate, `rizer-relup`,
   `rizer-release`) confirms the demand. By the close of phase 6
   the case is closed; the follow-on sweep across these three
   crates adds `from_source_bytes` once `rizer-erl-term` lands.
   Track in `plan.md` *Open questions*.
2. **`Version` shape.** v0.1 uses `String`. OTP says
   `string()`, which is an Erlang charlist (typically ASCII
   bytes). If a real-world appup carries a non-ASCII version
   identifier (unlikely; semver-style is universal), revisit.
3. **`SuspendTimeout::Millis(u64)`.** OTP says `int() > 0`;
   the upper bound of a positive Erlang integer is unbounded
   (bignum). v0.1 uses `u64`, which holds ~584 million years
   of milliseconds. If a future appup carries a literal bigint
   timeout (preposterous in practice), surface as
   `AppupError::BadInstructionField` rather than truncating.
4. **`Apply.args` term equality.** Property test round-trips
   args as `Vec<Term>`. Map-keyed terms inside args have
   non-deterministic insertion order through some ETF
   encoders; we exclude them from the property generator
   for v0.1. If a consumer surfaces a real `apply(M, F,
   [Map])` appup, revisit.
5. **Comment-preserving CST.** The `from_term` shape loses
   comments by construction (terms have none). When
   `rizer-erl-term` lands and a consumer wants comment-
   preserving edits, a separate CST view is the right shape;
   not this crate's surface.
6. **Fixture regeneration toolchain.** The xtask
   `gen-appup-fixtures` runs an escript identical in pattern to
   `gen-spec-fixtures`. It pins to the same `mise.toml` OTP
   toolchain. No new infrastructure earned.

## Notes on design choices

Three load-bearing decisions:

- **`from_term` only at v0.1.** End-to-end source-bytes
  parsing belongs in a shared foundation (`rizer-erl-term`),
  not duplicated across three view crates. Surfacing the gap
  now -- with a typed `from_term` that the future source path
  will compose with -- is honest and prevents the duplication
  trap. Three known consumers in this same phase justify the
  crate; we just do not ship it inside this one.
- **Source-order preservation in `upgrades` / `downgrades`.**
  OTP's `appup_search_for_version/2` is a linear walk; the
  matcher's behaviour for two overlapping regex entries
  depends on which appears first. A `BTreeMap`-keyed
  representation would silently reorder and break compatibility
  with OTP's matcher. `Vec<VersionedInstructions>` is faithful
  even though it loses cheap by-version lookup -- consumers
  needing that lookup compose their own helper.
- **Materialised defaults.** OTP allows
  `{update, foo}` (six implicit defaults) and
  `{update, foo, dynamic, default, soft, brutal_purge,
  brutal_purge, []}` (everything explicit). The typed
  `UpdateInstruction` populates all fields; the pretty-printer
  emits the shortest equivalent form. Consumers see one
  concrete shape, not eight wire variants -- the parsing
  burden lives in this crate, where it belongs.
