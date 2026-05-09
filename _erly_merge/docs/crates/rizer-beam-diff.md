# rizer-beam-diff

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; depends on `rizer-symbols`,
`rizer-beam-format`, `rizer-erl-ast`, and `rizer-etf` for the
`Term` type re-exported in attribute / compile-info diff values)

## What this crate is

A structural diff over two compiled BEAM modules. Input is a
pair of `rizer_beam_format::ParsedBeam` (or owned equivalents);
output is a `ModuleDiff` value enumerating what changed across
exports, imports, attributes, behaviours, callbacks, compile
info, and the absform-derived surface (when `Dbgi` is present
on both sides). The crate decides nothing about whether a
change is *safe* for hot code reload -- that is
`rizer-hcr-safety`'s job at a higher tier; it only surfaces the
*shape* of the change, deduplicated and normalised, so consumers
do not redo per-chunk sifting work.

This is the second crate of phase 6 (HCR safety primitives). The
forcing function is `rizer-hcr-safety` (phase 7), which consumes
a `ModuleDiff` plus a `SpecDiff` (from `rizer-spec-diff`) and
classifies the upgrade. `rizer-beam-diff` answers "what, at the
binary-module surface, is different?"; `rizer-spec-diff` answers
the analogous question for specs and types; `rizer-hcr-safety`
combines them with a safety policy.

Reference: `lib/kernel/src/code.erl` and `erts/preloaded/src/
erlang.erl` for the runtime's view of an upgraded module
(`code:soft_purge/1`, `code:purge/1`, the on-load hook, the
`-vsn` attribute), and `erts/emulator/beam/beam_load.c` /
`lib/compiler/src/beam_lib.erl` for the IFF chunk vocabulary
this crate diffs.

Nothing in this crate is wire-format; ADR 0008's differential-
oracle discipline applies via `rizer-beam-format`'s own oracle
upstream. This crate's correctness lies in deriving the diff
faithfully from already-decoded chunks; round-trip property tests
plus real-fixture pairs cover the surface.

## Scope

A single crate exposing a `ModuleDiff` value and per-axis diff
types, plus a single entry point that walks two `CompiledModule`
inputs once and emits the combined diff. Identity types live in
`rizer-symbols`; this crate does not define a parallel
`FunctionRef` or `ModuleRef`.

### Inputs

```text
pub struct CompiledModule {
    pub module: ModuleRef,
    pub exports: Vec<rizer_beam_format::Export>,
    pub imports: Vec<rizer_beam_format::Import>,
    pub attributes: Vec<(Atom, rizer_etf::Term)>,
    pub compile_info: Vec<(Atom, rizer_etf::Term)>,
    pub abstract_form: Option<Vec<rizer_erl_ast::Form>>,
}

pub fn from_parsed_beam(
    parsed: &rizer_beam_format::ParsedBeam<'_>,
) -> Result<CompiledModule, BeamDiffError>;
```

`from_parsed_beam` is a convenience that pulls the relevant
chunks via the `ParsedBeam` accessors (`exports()`, `imports()`,
`attributes()`, `compile_info()`, `dbgi()`) and decodes the
absform when `DebugInfo::Erlang` is present. Modules without
Dbgi (stripped binaries) get `abstract_form: None`; the diff
then degrades gracefully to chunk-only comparison.

`attributes` and `compile_info` are decoded from their `Attr` /
`CInf` ETF lists into `Vec<(Atom, Term)>` form: the OTP
representation is a proplist, but consumers downstream prefer
keyed access. Duplicate keys preserve their source order under
the same key in the vec; comparison is multiset-aware (see
`AttributesDiff`).

### Entry point

```text
pub fn diff_modules(
    left: &CompiledModule,
    right: &CompiledModule,
) -> ModuleDiff;
```

Total over both inputs. Walks each axis once. No errors: if both
inputs decoded cleanly enough to construct, the diff itself
cannot fail.

### Output

```text
pub struct ModuleDiff {
    pub module_name: ModuleNameDiff,
    pub exports: ExportsDiff,
    pub imports: ImportsDiff,
    pub attributes: AttributesDiff,
    pub behaviours: BehavioursDiff,
    pub compile_info: CompileInfoDiff,
    pub absform: Option<AbsformDiff>,
}

pub enum ModuleNameDiff {
    Same(ModuleRef),
    Changed { left: ModuleRef, right: ModuleRef },
}

pub struct ExportsDiff {
    pub added: BTreeSet<FunctionRef>,
    pub removed: BTreeSet<FunctionRef>,
}

pub struct ImportsDiff {
    pub added: BTreeSet<FunctionRef>,
    pub removed: BTreeSet<FunctionRef>,
}

pub struct AttributesDiff {
    pub added: BTreeMap<Atom, Vec<rizer_etf::Term>>,
    pub removed: BTreeMap<Atom, Vec<rizer_etf::Term>>,
    pub changed: BTreeMap<Atom, AttributeValueDiff>,
}

pub struct AttributeValueDiff {
    pub left: Vec<rizer_etf::Term>,
    pub right: Vec<rizer_etf::Term>,
}

pub struct BehavioursDiff {
    pub added: BTreeSet<Atom>,
    pub removed: BTreeSet<Atom>,
}

pub struct CompileInfoDiff {
    pub otp_release_changed: Option<(String, String)>,
    pub source_changed: Option<(String, String)>,
    pub options_changed: Option<(Vec<rizer_etf::Term>, Vec<rizer_etf::Term>)>,
    pub other: BTreeMap<Atom, AttributeValueDiff>,
}

pub struct AbsformDiff {
    pub records: RecordsDiff,
    pub callbacks_present: CallbacksPresenceDiff,
    pub functions_present: FunctionsPresenceDiff,
}

pub struct RecordsDiff {
    pub added: BTreeSet<Atom>,
    pub removed: BTreeSet<Atom>,
    pub changed: BTreeMap<Atom, RecordFieldsDiff>,
}

pub struct RecordFieldsDiff {
    pub added: Vec<Atom>,
    pub removed: Vec<Atom>,
    pub reordered: bool,
}

pub struct CallbacksPresenceDiff {
    pub added: BTreeSet<FunctionRef>,
    pub removed: BTreeSet<FunctionRef>,
}

pub struct FunctionsPresenceDiff {
    pub added: BTreeSet<FunctionRef>,
    pub removed: BTreeSet<FunctionRef>,
}
```

`BTreeSet` / `BTreeMap` (not `HashSet` / `HashMap`) so iteration
order is deterministic and consumers diffing two `ModuleDiff`s
or rendering them side-by-side benefit from stable order.

### `BeamDiffError`

```text
pub enum BeamDiffError {
    BeamFormat(rizer_beam_format::BeamError),
    ErlAst(rizer_erl_ast::ParseError),
    MissingModuleAtom { anno: Box<rizer_erl_ast::Anno> },
}
```

`BeamFormat` and `ErlAst` propagate errors from the upstream
crates verbatim (no re-wrapping noise). `MissingModuleAtom`
fires when `from_parsed_beam` cannot determine the module name
(no `-module` form in absform, no `Atom` chunk entry); rare in
practice but typed instead of panicked.

### Diff semantics

- **Module name.** Compared first; differs only when callers
  diff truly unrelated modules. `ModuleNameDiff::Changed` is the
  consumer's signal to question its inputs.
- **Exports / imports / behaviours.** Set-difference. An
  arity-changed export (`f/1` -> `f/2`) appears as one entry in
  `removed` and one in `added` rather than a synthetic
  "arity_changed" variant -- `f/1` and `f/2` are distinct
  functions in OTP's model, and consumers downstream can match
  on name to surface the renaming if they care.
- **Attributes.** Multiset-aware: OTP allows duplicate keys
  (`-vsn(...)` may appear multiple times in pathological cases).
  `AttributesDiff::changed` fires when both sides have the key
  but the value lists differ; `added` / `removed` cover keys
  unique to one side. `-behaviour(M).` is *both* an attribute
  and routed separately into `BehavioursDiff` for ergonomics.
- **Compile info.** Three first-class fields named because
  consumers care about them ubiquitously: `otp_release`,
  `source`, `options`. Everything else falls into `other`.
- **Absform diff.** Only computed when both sides have
  `Some(abstract_form)`. Surfaces what's *present*, not what
  changed in the body -- the body-level work belongs in
  `rizer-spec-diff` (specs / types / callbacks) and a future
  `rizer-funbody-diff` (function clauses). Records and
  function/callback names matter at the upgrade-safety layer
  because adding or removing them breaks ABI; this crate
  surfaces presence diffs, not body diffs.
- **Record-field reordering.** Detected because OTP records are
  positionally indexed -- a reorder breaks every caller.
  Field-list mismatch decomposes into added/removed (set diff)
  plus a `reordered: bool` flag on the surviving overlap.

## Out of scope

### Out of domain

- **Spec / type / callback signature diff.** That's
  `rizer-spec-diff`'s job. This crate surfaces *presence*
  (`-callback f/1` exists on right, not on left) but does not
  classify how a callback's signature changed.
- **Function-body / clause diff.** A function's body shape (clauses,
  guards, expressions) is not in scope. A separate
  `rizer-funbody-diff` (anticipated, deferred) would do that
  work; it earns its place when an HCR-safety consumer needs
  it. Body diffs are large and noisy and most upgrades intend
  to change bodies; the safety question is signature shape.
- **Bytecode-instruction diff.** The `Code` chunk is a stream
  of BEAM ops; instruction-level diff lands in `rizer-asm` (a
  future bytecode crate, not on the immediate roadmap). Not
  this crate.
- **Documentation diff** (the `Docs` chunk). Documentation
  changes are not load-bearing for upgrade safety; consumers
  who care can diff `parsed.documentation()` directly.
- **OTP version compatibility classification.** "Module compiled
  on OTP 25 vs OTP 28" surfaces here as a `compile_info`
  difference, not as a typed "incompatible" verdict; the
  classification is policy and lives in `rizer-hcr-safety`.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002. A
  `rizer-beam-diff-salsa` adapter is a focused sibling crate
  that ships when its scope is nailed down.
- **Three-way merge.** Surfacing the diff of `(A, B)` is in
  scope; resolving `(A, B, C)` for a release-management consumer
  is not. That's `rizer-relup`'s problem (anticipated).

### Deferred (with engineering reason)

- **Literal-pool diff.** Tool-builder test: an HCR-safety
  consumer wants to know if a function's literal arguments
  changed (e.g. baked-in port number). Engineering reason:
  `LitT` is decoded by `rizer-beam-format` but consumers of the
  literal pool need a stable index across the two sides --
  literals are pool-keyed positionally, and reordering produces
  spurious diffs. Lands once the literal-stability question
  is settled (likely a per-literal content hash).
- **Line-table diff.** Tool-builder test: two compiles of the
  same source produce the same `Line` chunk. Engineering reason:
  `Line` is non-load-bearing for upgrade safety (the runtime
  ignores it for code identity) and noisy across recompiles.
  Lands as opt-in if a debugger-tool consumer surfaces a need.
- **Attribute-value structural diff.** Tool-builder test: a
  `-vsn({1, 2, 3})` -> `-vsn({1, 2, 4})` should surface the
  tuple-element delta, not just "this term changed."
  Engineering reason: structural diff over `rizer_etf::Term`
  lands in `rizer-etf-diff` (anticipated, deferred); reusing it
  here is a single line. Until that crate exists, v0.1 ships
  whole-value comparison and `AttributeValueDiff` carries the
  raw `Vec<Term>` pair.
- **Cross-version absform normalisation.** Tool-builder test: a
  `-spec` form's representation differs slightly across OTP
  releases (column tracking, end-location stability).
  Engineering reason: the absform-side diff in this crate is
  presence-only, so cross-version anno noise does not affect
  the diff; structural anno-ignoring comparison is for
  `rizer-spec-diff`. Not a v0.1 concern here.
- **OTP-version-bump real-fixture pair.** Tool-builder test:
  the same module compiled across two OTP minor versions
  exercises `compile_info.otp_release_changed`. Engineering
  reason: the workspace pins a single OTP toolchain in
  `mise.toml` today; multi-version fixture regeneration would
  require either committing pre-built BEAMs (drift risk) or a
  multi-toolchain build pipeline. Lands once the
  multi-toolchain question is resolved (likely a
  `mise.toml`-companion file naming the secondary OTP
  release). Until then, the
  `compile_info.otp_release_changed` axis is exercised by
  hand-constructed `CompiledModule` unit tests, not by a real
  fixture.
- **Stable per-side membership sets in `BehavioursDiff`.**
  Tool-builder test: a consumer checking gen_server membership
  for both old and new sides wants `BehavioursDiff::old_members`
  / `new_members` directly. Engineering reason: v0.1 exposes
  only deltas (`added` / `removed`); per-side membership is
  reconstructable but requires a workaround. rizer-hcr-safety's
  `detect::gen_server_state` module hit this in phase 7 and
  worked around it by re-extracting `gen_server` membership
  from `CompiledModule.attributes` (raw ETF) on both sides.
  Stable `old_members` / `new_members` fields land when an
  additional consumer surfaces the need -- the phase-7
  workaround is the forcing-function exemplar.

## Definition of done for v0.1

- `from_parsed_beam` and `diff_modules` implemented; total over
  the documented input shapes.
- Every diff axis has unit tests covering: same input -> empty
  diff; one-side-only addition; one-side-only removal; both
  changed.
- Real-fixture corpus: at minimum two pairs committed under
  `crates/rizer-beam-diff/tests/fixtures/`:
  - same module compiled twice with no source change (must
    diff to empty),
  - one module with intentional surface deltas (export added,
    callback added, record field reordered, attribute value
    changed).
  A third pair (same module compiled across two OTP minor
  versions, exercising `compile_info.otp_release_changed`)
  lands later -- see Out of scope / Deferred. Fixtures
  regenerate via the recipe documented in
  `crates/rizer-beam-diff/tests/fixtures/README.md`. A
  `cargo xtask gen-beam-diff-fixtures` automation lands when
  consumer demand surfaces (see Open questions).
- Property test: `diff_modules(m, m)` is empty for any
  `CompiledModule m` constructible from a real fixture.
- `BeamDiffError` reachable on at least one constructed-input
  test case (missing module atom).
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`. All
  five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are decoded already by `rizer-beam-format` and
`rizer-erl-ast`; trust is inherited. Malformed inputs cannot
reach this crate (those paths return `BeamFormat` /
`ErlAst` errors at construction time). Same-access caveat: a
user diffing their own modules.

## Performance budget

- Workload: per-pair. Typical OTP module pair has tens of
  exports / imports, sub-thousand attribute entries, and a
  handful of behaviour declarations. Largest realistic pairs
  (the OTP compiler, Mnesia) reach low thousands of entries
  per axis.
- Budget: under 5 ms per typical pair; sub-100 ms on
  worst-case OTP-internals pairs. Diff is O(n + m) per axis
  via `BTreeMap` insertion + lookup; the log-factor is
  invisible against decode cost upstream.
- Benchmarks: not earned at v0.1. The crate is downstream of
  expensive decode work; consumers measure end-to-end (decode
  + diff) and the diff layer is rarely the bottleneck. Adding
  a Criterion target before a profiled regression appears is
  premature optimisation.

## Test strategy

- **Unit tests.** Hand-construct `CompiledModule` values for
  each axis; assert the produced `ModuleDiff` shape. Hand-
  construct one input per `BeamDiffError` variant; assert the
  variant fires. ASCII fixtures.
- **Real-fixture diff tests.** Decode committed BEAM pairs
  via `rizer-beam-format`, run `from_parsed_beam` on each side,
  call `diff_modules`, assert structural digest matches the
  committed expected digest. Digest format: a small JSON-or-TOML
  fingerprint summarising counts per axis (`exports.added: 0,
  exports.removed: 1, ...`), regenerable via `cargo xtask
  gen-beam-diff-fixtures`.
- **Property tests.** Idempotence: `diff_modules(m, m)` is
  empty for any real-fixture-derived `m`. Symmetry inversion:
  `diff_modules(a, b).exports.added ==
  diff_modules(b, a).exports.removed` (and likewise for
  removed). Small `proptest` generator over `CompiledModule`
  shapes covers these.
- **No fuzz target.** Input space is bounded by the upstream
  parsers, which already have fuzz coverage at their layer.
  Adding a fuzz target here would re-test the same surface.

## Runtime stance

Sans-io per ADR 0002. Pure data + diffing. `Send + Sync +
'static` at the public surface. Std-only plus `rizer-symbols`,
`rizer-beam-format`, `rizer-erl-ast`, `rizer-etf` (the last
re-export-only, for `Term` types in attribute / compile-info
values). No `unsafe`, no panics on user input.

## Open questions

1. **Absform diff scope.** v0.1 ships *presence* (records,
   callbacks, functions). If `rizer-hcr-safety` later wants
   record-arity-changed delta or function-arity-changed delta
   surfaced separately, that's an extension to `RecordsDiff`
   / `FunctionsPresenceDiff` rather than a new axis. Revisit
   when forced.
2. **Term equality semantics for attribute values.** v0.1 uses
   `PartialEq` on `rizer_etf::Term`, which is structural. If a
   future fixture surfaces a "same value, different decode
   shape" case (unlikely given `rizer-etf`'s canonical
   widening), revisit.
3. **Multi-attribute key ordering.** OTP allows duplicate
   attribute keys; v0.1 compares the value-vec under each key
   as an ordered sequence (preserving source order). A
   multiset-equal-but-different-order case would surface as a
   diff today; if real-world consumers want order-insensitive
   compare, add a flag.
4. **Record-field-type comparison.** A `-record(point, {x, y
   :: integer()})` -> `-record(point, {x, y :: float()})`
   change is detected as `reordered: false, added: [], removed:
   []` because field names match. Field-type diff lives in
   `rizer-spec-diff` (records compile to a typed-record-field
   absform that `rizer-spec` already sees); revisit when that
   crate's surface is concrete.
5. **Fixture regeneration toolchain.** v0.1 ships hand-curated
   real-fixture pairs with the regen recipe documented in
   `tests/fixtures/README.md`. A `cargo xtask
   gen-beam-diff-fixtures` automation is deferred --
   the fixture set is small and stable enough that the manual
   recipe holds, and the xtask earns its place when a consumer
   surfaces a need (e.g. a fixture-churn pattern that the
   manual recipe makes painful).

## Notes on design choices

Three load-bearing decisions:

- **Owned `CompiledModule`, not borrowed.** `ParsedBeam<'a>` is
  borrowed; if `CompiledModule` borrowed too, callers diffing
  modules from disparate sources (different file reads,
  different lifetimes) would fight the borrow checker.
  `CompiledModule` owns its decoded chunks; the cost is one
  clone per axis at construction, paid once.
- **Presence-only absform diff.** Body-level diff is a
  different scope (function definitions change in nearly every
  upgrade; the safety question is *signature* shape). Surfacing
  records / callbacks / functions as present-or-absent is
  enough for HCR-safety policy questions; deeper analysis is
  upstream of those policies.
- **Arity-changed exports as remove + add.** Modelling `f/1
  -> f/2` as a special "arity_changed" entry would invite a
  modelling debate (is `f/1 -> f/2` the same function?) that
  the consumer should answer, not us. Set-difference keeps the
  representation honest; consumers who want the rename heuristic
  apply it themselves.
