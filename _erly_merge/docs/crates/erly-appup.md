# erly-appup

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; depends on `erly-symbols` and
`erly-etf`)

## What this crate is

A view over the typed term shape of an Erlang `.appup` file: a
single `{Vsn, [{UpFromVsn, Instructions}, ...], [{DownToVsn,
Instructions}, ...]}` term enumerating the high-level and
low-level upgrade and downgrade instructions OTP's
`release_handler` understands. Input is a `erly_etf::Term`
(typically read from a `.appup` source file via OTP's
`file:consult/1` and re-encoded as ETF for our consumption);
output is a typed `Appup` value with each instruction modelled
as a sum-type variant. The crate decides nothing about whether
the instructions are *applicable* to a given module pair, *safe*
under a given runtime, or *compatible* with the module graph;
it surfaces the *shape* of the upgrade plan, normalised once so
tool builders do not redo the per-instruction sifting work.

This is the fourth crate of phase 6 (HCR safety primitives).
`erly-appup` answers "what did the developer write down?";
`erly-relup` (next) answers the analogous question for compiled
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
instruction types, a `from_term` entry point that consumes an
`erly_etf::Term`, a pretty-printer that emits source-level
Erlang, and a typed `AppupError` for malformed input.

### Input shape

```text
pub fn from_term(term: erly_etf::Term) -> Result<Appup, AppupError>;
pub fn from_source_bytes(bytes: &[u8]) -> Result<Appup, AppupError>;
```

Two input paths. `from_term` accepts a parsed
[`erly_etf::Term`] (typically from a downstream `file:consult`
that captured the `.appup` term as ETF). It takes the term by
value so the subterms it keeps -- `{advanced, Extra}` change
payloads, `code_change` extras, `sync_nodes` ids, and
`sync_nodes` / `apply` argument lists are all arbitrary user
terms -- are moved out rather than deep-copied; callers who need
the input term afterwards clone before calling. The contract
matches `erly_erl_ast::parse_forms`. `from_source_bytes`
accepts raw `.appup` source bytes and composes
`erly_erl_term::parse_term` with `from_term`; source-position
errors from the term parser surface as `AppupError::SourceParse`,
which carries the typed `erly_erl_term::ParseError` (with
`line` / `col` fields) via `#[source]`.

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
A caller reordering the list would change the matcher's
behaviour for two overlapping regex entries; we preserve order
to stay faithful to OTP's semantics. `BTreeMap` would lose this.

`VersionRegex` carries raw bytes (OTP says `binary()`); the
canonical interpretation is "compile against the OTP `re`
module's PCRE syntax." erly-appup does not execute the regex;
it surfaces the bytes faithfully and leaves matcher choice to
tool builders (most will reach for `regex` or `pcre2`).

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
    Restart,
    Reboot,

    // Low-level (post-systools-translation forms; release_handler-1 forms)
    LoadObjectCode { application: Atom, vsn: Version, modules: Vec<Atom> },
    PointOfNoReturn,
    Load(LoadLowInstruction),
    Remove(RemoveLowInstruction),
    Purge(Vec<Atom>),
    Suspend(Vec<SuspendTarget>),
    Resume(Vec<Atom>),
    CodeChange { mode: CodeChangeMode, targets: Vec<(Atom, erly_etf::Term)> },
    Stop(Vec<Atom>),
    Start(Vec<Atom>),
    SyncNodes { id: erly_etf::Term, nodes: SyncNodesSource },
    Apply { module: Atom, function: Atom, args: Vec<erly_etf::Term> },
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
pub enum SuspendTimeout { Default, Infinity, Millis(NonZeroU64) }
pub enum Change { Soft, Advanced(erly_etf::Term) }  // {advanced, Extra}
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
    Mfa { module: Atom, function: Atom, args: Vec<erly_etf::Term> },
}
```

The defaults in the comments (`default: dynamic`, `default:
BrutalPurge`, etc.) follow the appup doc verbatim. `from_term`
materialises defaults during parsing. The supervisor shorthand
`{update, Mod, supervisor}` follows OTP's `systools_rc`
expansion and materialises as `static`, `default`, `{advanced,
[]}`, brutal purges, and no dependencies. The caller always
sees a fully-populated `UpdateInstruction`, never a "this field
is Default and you have to know what that means" sentinel.

`Restart`, `Reboot`, `PointOfNoReturn`, `RestartNewEmulator`,
and `RestartEmulator` are bare atoms in the appup source (not
tuples); the variants take no fields. OTP's
`systools_rc:check_op/1` accepts `restart` and `reboot` as
action-level instructions even though they are not valid
low-level relup script instructions.

### Pretty-printer

```text
pub fn print_appup(appup: &Appup) -> String;
pub fn print_instruction(instr: &Instruction) -> String;
```

Output is source-level Erlang (the same shape OTP's
`file:consult` would parse back). ASCII; no smart quotes, no
em-dashes. Atoms quoted per `erl_scan` rules (erly-spec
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
    MalformedInstructionList { side: VersionSide, detail: String },
    UnknownInstructionTag { tag: String },
    UnsupportedInstructionShape { tag: String, expected_arities: &'static [u8], actual_arity: usize },
    BadInstructionField { tag: &'static str, field: &'static str, detail: String },
    EtfShapeMismatch { expected: &'static str, found: &'static str },
    SourceParse { source: erly_erl_term::ParseError }, // from from_source_bytes only
}

pub enum VersionSide { Up, Down }

pub enum ToplevelDetail {
    NotATuple,
    BadArity { actual_arity: usize },
    CurrentVsnNotString,
    UpgradesNotList,
    DowngradesNotList,
}
```

Errors carry **no `Anno`**. Unlike `erly-spec`, `.appup` source
text never reaches this crate. The Term we receive has no source
positions; callers that want positional diagnostics carry them
in a parallel structure. The `from_source_bytes` path preserves
`erly-erl-term`'s typed `ParseError` in the `SourceParse` variant
(see design choices), so structured position access (`line`,
`col`, `kind`) is available directly off the returned error
without re-running `erly_erl_term::parse_term`. That type is
re-exported at the crate root as
`pub use erly_erl_term::ParseError as ErlTermParseError;`, so
callers can name it without adding `erly-erl-term` as a direct
dependency. It is aliased rather than re-exported under its own
name, following `erly-project-lock`: a bare `ParseError` at this
root would read as "the appup failed to parse", when what failed
is the Erlang term syntax underneath it.

The crate root also re-exports `erly_etf::Term` and
`erly_symbols::Atom`: `from_term` takes a `Term`,
`Instruction::CodeChange.targets` carries one, and the application
and module names on the instructions are `Atom`s.

`UnknownInstructionTag` covers a tag we do not recognise (e.g. a
future OTP extension). It is a `Result::Err`, not a panic;
callers can choose to skip-and-continue, log, or fail hard.
`UnsupportedInstructionShape` covers a known tag with the wrong
arity (e.g. a five-tuple `{update, ...}` that does not match any
of the six accepted arities: 2, 3, 4, 6, 7, 8).

`BadInstructionField` is the per-field validation error
(`PrePurge` not a recognised atom, `Timeout` not a positive
integer / `default` / `infinity`, etc.). The `detail` string is
human-readable; the fixed `tag` and `field` strings let
callers pattern-match programmatically.

## Out of scope

### Out of domain

- **Cross-application validation.** Whether `{update, foo,
  ...}` references a module that exists in the application's
  module list, or whether the listed `DepMods` are real, is the
  job of an analyzer that has both the appup and the application
  graph. This crate sees the appup in isolation and surfaces only
  intra-term shape errors.
- **Applicability checking.** Whether the appup's instructions
  are *appropriate* for the actual diff between two compiled
  modules (e.g. an `update` with `Change = soft` against a
  module that needs `code_change/3`) is policy at a higher
  tier, in an analyzer that holds both the appup and the
  compiled beam pair.
- **Regex matching against version strings.** Surfacing the
  regex bytes is in scope; executing them against a candidate
  version is a separate runtime concern. Different tool
  builders pick different regex engines (`regex` vs `pcre2`
  vs OTP's `re`), and OTP's `re` binds to a forked PCRE that
  is not 100% upstream-PCRE-compatible. Baking one engine in
  here would force a single choice on every caller. An
  integrated matcher, if it earns its place, belongs in a
  focused `erly-appup-match` sibling, not in this parser.
- **Generating an appup from a module diff.** A `erly-appup-
  synth` crate (anticipated, not on the roadmap) would suggest
  appup instructions given a `ModuleDiff`. Different shape;
  not this crate.
- **Translating high-level to low-level instructions.** OTP's
  `systools_make` does this when generating a relup; we surface
  the appup as written. `erly-relup` (next) consumes already-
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
  `erly-appup-salsa` adapter, if it earns its place, ships as
  a focused sibling with its own scope doc.

### Deferred (with engineering reason)

- **Pretty-printer comment preservation.** A developer's
  `%% upgrade from 1.2.3` comment would be expected to survive
  a round-trip through parse then print. *Engineering reason:*
  comments live in source syntax; ETF terms have none. The
  `from_term` path receives a comment-stripped term by
  construction. Comment-preserving round trips need a CST-
  emitting parser layered on `erly-erl-term` (which has
  landed, but only as a typed-term parser, not a CST); that
  is a separate surface, not v0.1 of this crate.
- **OTP-version-bump real fixtures.** *Engineering reason:*
  same constraint as `erly-beam-diff`. The workspace pins a
  single OTP toolchain in `mise.toml`, and multi-version
  fixture regeneration is the open workspace-wide question.
  v0.1 ships single-toolchain fixtures; multi-toolchain
  coverage follows whatever the workspace settles on.

## Definition of done for v0.1

- `from_term` implemented; total over the documented term
  shape (`update` accepts 2-, 3-, 4-, 6-, 7-, and 8-tuple
  forms; other instructions accept 1-5-element tuples per
  their OTP wire shapes; 9 high-level + 14 low-level
  instruction tags). Unsupported tags surface as
  `AppupError::UnknownInstructionTag`.
- All `AppupError` variants reachable; each has a unit test
  triggering it on a constructed input.
- Round-trip property: for every `Instruction` variant,
  `from_term(to_term(instr)) == Ok(original)` -- the parser is
  inverse to a typed-to-Term builder used by the proptest.
  The full pretty-printer round-trip
  (`from_term(parse-of-print(instr)) == original`) is now
  unblocked by `erly-erl-term` and tractable via
  `from_source_bytes(print_instruction(...).as_bytes())`;
  per-variant unit tests of `print_instruction` cover the
  current discipline. Promoting the print round-trip into
  the proptest is a small follow-on enhancement, not a v0.1
  closure bullet.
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
  `crates/erly-appup/tests/fixtures/`. Fixtures regenerate via
  `cargo xtask gen-appup-fixtures`, which runs an Erlang
  escript that calls `file:consult/1` on each `.appup` source
  file and emits the resulting term as ETF (the same fixture
  shape `erly-spec` uses).
- Unit tests for hand-constructed terms covering every
  high-level and low-level instruction variant.
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`. All
  five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are `erly_etf::Term` from `erly-etf`, which inherits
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
  values, moving the arbitrary-term payloads out of the input
  rather than copying them; that is `O(n)` in the term node
  count.
- Benchmarks: not earned. The crate is not in any hot loop;
  tool builders parse one appup per application per analysis
  pass. If a future incremental analyzer surfaces a perf
  concern, reconsider.

## Test strategy

- **Instruction unit tests** (`tests/unit_term_shapes.rs`, 45
  tests): per-instruction-tag hand-constructed `Term` values;
  asserts `Instruction` shape for all tags including the seven
  `update` arities.
- **Error unit tests** (`tests/unit_errors.rs`, 26 tests):
  per-`AppupError`-variant negative paths.
- **Printer regression tests**
  (`tests/unit_printer_regressions.rs`, 6 tests): round-trip
  safety for the generic `Term` printer. Terms the printer cannot
  render back to valid Erlang source get a deliberately-unlexable
  placeholder; each begins with `@@`, which is not a valid Erlang
  token start, so a re-parse fails loud rather than silently
  materialising a different `Term`:
  - `@@non_printable_{type}@@` -- for term shapes that do not
    appear in real appups (`Pid`, `Port`, `Ref`, `Export`,
    `NewFun`, `BitBinary`, `Map`); `{type}` is the term-type
    name (e.g. `@@non_printable_map@@`).
  - `@@bignum_overflow@@` -- for a `BigInt` whose magnitude
    exceeds the 16 base-256 digits a `u128` can reconstruct.
  - `@@bignum_narrow@@` -- for a `BigInt` whose magnitude fits in
    an `i32`, or which carries a non-canonical trailing zero
    digit. Either re-parses as a different `Term` (`SmallInteger`
    / `Integer`, or a shorter digit vector). OTP's encoder never
    emits `SMALL_BIG_EXT` in that range, so the placeholder costs
    nothing on real input.

  Two shapes are rendered exactly rather than poisoned. Floats go
  through `erly_etf::push_float_literal`, the workspace's single
  float renderer, so an integer-valued float keeps its decimal
  point and re-parses as a `Float` rather than an integer. An
  improper list with zero elements prints its tail alone, since
  `[ | Tail]` is not valid Erlang syntax and an empty list
  prepended to X is X.
- **Source-bytes end-to-end tests** (`tests/source_bytes.rs`,
  7 tests): `from_source_bytes` validation composing `from_term`
  + `erly-erl-term`.
- **Real-fixture round-trip tests** (`tests/realfixture.rs`, 2
  tests): decode committed `.appup` fixtures; assert structural
  equality (regenerated via `cargo xtask gen-appup-fixtures`).
- **Round-trip property tests**
  (`tests/proptest_round_trip.rs`, 6 tests including 2
  `proptest!` blocks): `from_term(to_term(instr)) == Ok(instr)`
  for arbitrary `Instruction` values; print-then-parse round
  trips. Constraints: no `Term::Map` inside `Apply.args` for
  v0.1.
- **Oracle posture (ADR 0008 + ADR 0010 inherit).** Nothing in
  this crate is wire-format; inputs come from `erly_etf::Term`
  (oracle-backed). Core logic is walking the term shape and
  materialising defaults. Per ADR 0010's "inherits" criterion,
  the real-fixture corpus + round-trip property tests substitute
  for a standalone oracle TOML; the OTP-side correctness check
  comes via `gen-appup-fixtures` running `file:consult/1` on
  each input. The seven-arity `update` dispatch (the
  bias-risk-adjacent step) is pinned by dedicated unit tests
  for each arity-to-default mapping. `erly-appup` is an
  explicit exemplar in the ADR 0010 decision record.
- **No fuzz target.** Input space is bounded by `erly-etf`'s
  `Term`, which already has fuzz coverage at its layer. Adding
  one here would re-test the same surface.

## Runtime stance

Sans-io per ADR 0002. Pure data + parser + pretty-printer.
`Send + Sync + 'static` at the public surface. Std-only plus
`erly-symbols`, `erly-etf`, and `erly-erl-term` (the latter
for the `from_source_bytes` entry composed with `from_term`).
No `unsafe`, no panics on user input.

## Open questions

1. **`Version` shape.** v0.1 uses `String`. OTP says
   `string()`, which is an Erlang charlist (typically ASCII
   bytes). If a real-world appup carries a non-ASCII version
   identifier (unlikely; semver-style is universal), revisit.
2. **`SuspendTimeout::Millis(u64)`.** OTP says `int() > 0`;
   the upper bound of a positive Erlang integer is unbounded
   (bignum). v0.1 uses `u64`, which holds ~584 million years
   of milliseconds. If a future appup carries a literal bigint
   timeout (preposterous in practice), surface as
   `AppupError::BadInstructionField` rather than truncating.
3. **`Apply.args` term equality.** Property test round-trips
   args as `Vec<Term>`. Map-keyed terms inside args have
   non-deterministic insertion order through some ETF
   encoders; we exclude them from the property generator
   for v0.1. If a real-world `apply(M, F, [Map])` appup
   surfaces in the wild, revisit.
4. **Comment-preserving CST.** The `from_term` shape loses
   comments by construction (terms have none). A CST-emitting
   parser layered on `erly-erl-term` (which ships only a
   typed-term parser today) is the right shape for comment-
   preserving edits; not this crate's surface.
5. **Fixture regeneration toolchain.** The xtask
   `gen-appup-fixtures` runs an escript identical in pattern to
   `gen-spec-fixtures`. It pins to the same `mise.toml` OTP
   toolchain. No new infrastructure earned.

## Notes on design choices

Four load-bearing decisions:

- **Two-entry input shape.** `from_term` accepts a parsed
  `erly_etf::Term`; `from_source_bytes` composes
  `erly_erl_term::parse_term` with `from_term`. Source-
  parsing logic lives in a shared foundation (`erly-erl-term`),
  not duplicated across three view crates: this crate, plus
  `erly-relup` and `erly-release`. Both entries surface
  the same `AppupError` so callers can hand off to a single
  error handler regardless of which entry they used.
- **Structured `SourceParse { source:
  erly_erl_term::ParseError }` over a flat detail string.** The
  source-bytes path preserves `erly-erl-term`'s typed
  `ParseError` (with `#[source]`), so callers get `line` / `col`
  / `kind` fields for programmatic extraction and can walk the
  source chain via `std::error::Error::source`. This mirrors
  `erly-release`'s `SourceParse { source:
  erly_erl_term::ParseError }` and satisfies the AGENTS.md
  resilience discipline against flattening a typed error into a
  too-narrow slot. The coupling to `erly-erl-term`'s error type
  is deliberate: `erly-appup` already depends on that crate for
  parsing, so re-exposing its typed error costs no new dependency.
- **Source-order preservation in `upgrades` / `downgrades`.**
  OTP's `appup_search_for_version/2` is a linear walk; the
  matcher's behaviour for two overlapping regex entries
  depends on which appears first. A `BTreeMap`-keyed
  representation would silently reorder and break compatibility
  with OTP's matcher. `Vec<VersionedInstructions>` is faithful
  even though it loses cheap by-version lookup; callers
  needing that lookup compose their own helper.
- **Materialised defaults.** OTP allows
  `{update, foo}` (six implicit defaults) and
  `{update, foo, dynamic, default, soft, brutal_purge,
  brutal_purge, []}` (everything explicit). The typed
  `UpdateInstruction` populates all fields; the pretty-printer
  emits the shortest equivalent form. Callers see one
  concrete shape, not eight wire variants; the parsing
  burden lives in this crate, where it belongs.
