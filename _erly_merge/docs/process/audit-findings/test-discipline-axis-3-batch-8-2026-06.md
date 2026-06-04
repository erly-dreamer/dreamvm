# Test-discipline sweep -- axis-3 batch 8, 2026-06

Twelve-crate slice: profiler-output codec (instrument), blocking client
(instrument-blocking), trace wire format (trace-events), trace lifecycle
(trace-blocking), mnesia decoder, beam disassembler and differ,
types-stdlib corpus, spec-lowering, Erlang doc scanner (edoc), Elixir doc
scanner (exdoc), Core Erlang decoder. Continues from batches 1-7.

## Slice

erly-instrument, erly-instrument-blocking, erly-trace-events,
erly-trace-blocking, erly-mnesia, erly-beam-disasm, erly-beam-diff,
erly-types-stdlib, erly-spec-lower, erly-edoc, erly-exdoc,
erly-core-erlang.

## Methodology

Same as batches 1-7:

1. Listed all test files (`find crates/<name>/tests -name "*.rs"`) and
   source files containing `#[cfg(test)]` blocks.
2. Scanned for `#[ignore]` attributes -- both bare and annotated.
3. Checked self-skip discipline: realotp / live tests should use an
   availability probe returning early (not `#[ignore]`).
4. Verified round-trip property tests exist for encode/decode pairs
   where claimed or expected.
5. Verified oracle coverage (ADR 0008) for format/protocol crates.
6. Checked for fabricated stub returns.
7. Verified scope-doc DoD and test-strategy claims match what ships in
   the test files, including file names and test counts.
8. Spot-checked lifecycle and wire-encoding tests for coverage gaps.

## Findings

### erly-instrument

**Finding 1: Test strategy does not name any test files or give test
counts; two external test files and 34 tests ship without any filename
reference in the scope doc.**

- **Test strategy** (`docs/crates/erly-instrument.md`, lines 413-426):
  four bullets (Unit tests, Real fixtures, Differential oracle, Property
  tests) with no filenames, no counts.
- **Actual test files**:
  - `tests/unit.rs` (32 tests + 2 proptest! blocks): per-error-variant
    tests; `NotEnabled` envelope recognition; mfa-origin / pid-origin /
    port-origin shape decoding; empty-list `allocations` field
    acceptance; histogram-arity preservation; arbitrary-bytes
    never-panic proptest for both `parse_allocations_bytes` and
    `parse_carriers_bytes`.
  - `tests/oracle.rs` (1 test): ADR 0008 differential oracle asserting
    shape (histogram-start, width, origin/carrier counts, sorted
    block-type atom sets, `unscanned_seen` flag) against
    `instrument_oracle.toml` for three committed ETF fixtures.
- **No probe.rs** -- correct. `erly-instrument` is a runtime-output
  decoder over plain ETF bytes; ADR 0018 does not apply (no file-format
  detection role; the ETF version byte belongs to `erly-etf`).
- **Severity**: drift (test strategy describes the discipline in outline
  but omits all filenames and counts; a reader checking coverage cannot
  verify the scope doc without reading the source tree).
- **Resolution**: Extend the test strategy section with per-file bullets
  naming `tests/unit.rs` (32 tests + 2 proptest cases) and
  `tests/oracle.rs` (1 test over three fixtures).

No `#[ignore]`. Oracle discipline correct. No fabricated stubs.

### erly-instrument-blocking

**Finding 2: Test strategy does not name any test files or counts;
five external test files (39 tests) and three inline test modules
(31 tests) are absent from the documented strategy.**

- **Test strategy** (`docs/crates/erly-instrument-blocking.md`, lines
  474-496): five bullets (unit tests for options / reply unwrapping /
  per-error-variant; mock-adapter test; real-fixture integration test;
  no fuzz; no proptest) with no file names or counts.
- **Actual external test files**:
  - `tests/options_encoding.rs` (19 tests): golden ETF blobs for each
    `AllocationsOptions` / `CarriersOptions` field combination and each
    `AllocationFlags` permutation.
  - `tests/reply_unwrapping.rs` (12 tests): `{ok, Term}` -> decoded
    value; `{error, not_enabled}` -> `NotEnabled`; malformed shape ->
    `UnexpectedReply`; decode mismatch -> `Decode { source }`.
  - `tests/cleanup.rs` (4 tests): `allocations -> carriers ->
    allocations` sequence on one `InstrumentClient` (Behavioural
    guarantee 2: reentrant in sequence); `Drop` sends no extra
    envelopes; connection stays usable after a `Decode` error.
  - `tests/adapter_errors.rs` (2 tests): `InstrumentClientError::Adapter`
    when `MockAdapter::failing()` is wired; exercises the `send_msg`
    error path.
  - `tests/realotp.rs` (2 tests): happy-path `allocations` +
    `carriers` with default options against the mise-pinned OTP node.
- **Actual inline test modules**:
  - `src/error.rs` (10 tests): per-`InstrumentClientError` variant
    `Display` and `From` impl coverage.
  - `src/client.rs` (5 tests): internal state-machine guards.
  - `src/options.rs` (16 tests): options-encoding helpers covering
    every `AllocationsOptions` and `CarriersOptions` field path.
- **Self-skip**: `tests/realotp.rs` uses `OtpFixture::start(...)
  -> Option` returning `None` when `epmd`/`erl` are absent. Correct
  discipline; no `#[ignore]`.
- **Severity**: drift (test strategy describes the discipline in outline
  but omits all filenames and counts; 70 tests across 8 locations are
  undocumented).
- **Resolution**: Extend the test strategy with per-file bullets naming
  each external test file with its count, and add a bullet for the
  inline test modules in `src/error.rs`, `src/client.rs`, and
  `src/options.rs`.

No fabricated stubs. ADR 0016 oracle carve-out correctly stated.

### erly-trace-events

**Finding 3: Test strategy does not mention `tests/probe.rs` (16 tests),
which exercises the ADR 0018 `probe()` function declared in the crate's
public API.**

- **Test strategy** (`docs/crates/erly-trace-events.md`, lines
  884-915): four bullets (unit tests, real fixtures, differential
  oracle, property tests). The DoD (lines 821-828) does name
  `tests/streaming_resync.rs` as the ADR 0020 test location, so the
  DoD/test-strategy gap is specifically `probe.rs`.
- **Code**: `crates/erly-trace-events/tests/probe.rs` (16 `#[test]`
  functions): positive cases for each of the four committed fixture
  types (basic-procs, call-return, gc-events, send-recv); negative
  cases for 12 foreign formats (halt-log, wrap-log, fprof trace, cprof
  ETF, DETS, ETS snapshot, Gleam cache, BEAM IFF, ETF nil, crash dump,
  empty bytes, all-zeros). The mutual-exclusion property (trace bytes
  that `erly-fprof::probe` accepts are accepted; bytes that pass other
  probes are rejected) is verified inline.
- **Public API**: `pub fn probe(bytes: &[u8]) -> bool` (scope doc line
  89) is declared with an ADR 0018 citation including a note about
  ordering obligations relative to `erly-disk-log::probe`.
- **Severity**: drift (probe() has ADR 0018 obligations and a 16-test
  suite; both are absent from the test strategy -- same structural gap
  as Findings 3, 7, 8, 10, 11, 12 in batch 7).
- **Resolution**: Add a test strategy bullet: "ADR 0018 probe tests
  (`tests/probe.rs`, 16 tests): positive cases for each of the four
  committed fixture types; negative cases for 12 foreign formats;
  mutual-exclusion property relative to `erly-fprof::probe` and
  `erly-disk-log::probe`."

No `#[ignore]`. Oracle, property-test, and streaming-resync discipline
all correct. No fabricated stubs. Five test files total.

### erly-trace-blocking

**Finding 4: Test strategy does not name any test files or counts;
six external test files (35 tests) and three inline test modules
(21 tests) are absent from the documented strategy.**

- **Test strategy** (`docs/crates/erly-trace-blocking.md`, lines
  785-823): four bullets (unit tests, real-fixture integration test
  pair, no oracle, no fuzz/proptest) with no file names or counts.
- **Actual external test files**:
  - `tests/recipe_encoding.rs` (24 tests): golden ETF blobs for each
    `PatternAction` variant, each `PatternScope` variant, each
    `ProcessSelector` variant, limits encoding, `Pattern::Raw(Term)`
    validation.
  - `tests/cleanup.rs` (3 tests): `Drop` issues the `dbg:stop_clear`
    RPC; explicit `stop()` issues it immediately; double-cleanup is
    harmless (no extra RPC envelope).
  - `tests/badrpc_routing.rs` (2 tests): `{badrpc, Reason}` reply
    surfaces as `TraceClientError::RemoteRefused`.
  - `tests/nodedown_routing.rs` (1 test): dist channel close during
    a pending RPC surfaces as `TraceClientError::NodeDown`.
  - `tests/adapter_errors.rs` (2 tests): `MockAdapter::failing()`
    surfaces `TraceClientError::Adapter` on send failure.
  - `tests/realotp.rs` (3 tests): happy-path iterate-to-completion,
    explicit stop mid-session, post-condition trace state cleared.
- **Actual inline test modules**:
  - `src/session.rs` (15 tests): `Limits` enforcement unit tests
    (max_events, max_duration, read_timeout, constructor rejection).
  - `src/limits.rs` (4 tests): per-limit-combination boundary cases.
  - `src/error.rs` (2 tests): `TraceClientError::Display` correctness.
- **Self-skip**: `tests/realotp.rs` uses `OtpFixture::start(...)
  -> Option` returning `None`. Correct discipline; no `#[ignore]`.
- **Severity**: drift (56 tests across 9 locations undocumented).
- **Resolution**: Extend the test strategy with per-file bullets for
  each external test file and the inline test modules.

No fabricated stubs. ADR 0016 oracle carve-out correctly stated.

### erly-mnesia

**Finding 5: Test strategy does not mention inline tests in
`src/cstruct.rs` (22 tests covering `dominant_storage` and
`storage_for_node` logic).**

- **Test strategy** (`docs/crates/erly-mnesia.md`, lines 875-894):
  four bullets (unit tests, real fixtures, differential oracle,
  property tests) with no filenames or counts.
- **Code**: `crates/erly-mnesia/src/cstruct.rs` contains a
  `#[cfg(test)]` module (line 658) with 22 `#[test]` functions:
  - 5 `dominant_storage` tests covering all pairwise precedence rules
    (disc_copies beats ram_copies, disc_only_copies, external; explicit
    storage wins over absent storage; heterogeneous sets resolve to the
    highest-precedence member).
  - 14 `storage_for_node` tests: single-node storage classification
    for each of the four storage types; heterogeneous multi-node
    cluster layout; unknown-node returns `None`; empty
    `storage_properties` returns `None`.
  - 3 `Cstruct::dominant_storage` integration tests: end-to-end from
    a constructed `Cstruct` value.
- These inline tests are the load-bearing coverage for `Cstruct`'s
  storage-classification logic; the real-fixture oracle pins the
  schema shapes but does not exercise the `dominant_storage` precedence
  rules directly (those require constructed inputs to reach the
  pairwise boundary cases).
- **Severity**: drift (22 inline tests for schema logic central to
  `Cstruct`'s contract are absent from the test strategy; a reader
  auditing coverage would miss them entirely).
- **Resolution**: Add a test strategy bullet: "Inline unit tests in
  `src/cstruct.rs` (22 tests): `dominant_storage` pairwise-precedence
  rules; `storage_for_node` single-type and heterogeneous layouts;
  unknown-node `None` returns."

No `#[ignore]`. Oracle and property-test discipline correct. No
fabricated stubs.

### erly-beam-disasm

**Finding 6: Test strategy does not name any test files or give counts;
three external test files (23 tests) and three inline test modules
(41 tests) are absent from the documented strategy.**

- **Test strategy** (`docs/crates/erly-beam-disasm.md`, lines 296-347):
  four bullets (differential oracle, unit tests for operand decoder,
  corrupt-input tests, fuzz deferred) with no file names or test
  counts.
- **Actual external test files**:
  - `tests/disasm_oracle.rs` (2 tests): ADR 0008 differential oracle;
    per-fixture structural assertions via the adapter that bridges
    `beam_disasm`'s reshaping model to our faithful wire-order
    `Vec<Operand>` model.
  - `tests/disasm_smoke.rs` (3 tests): basic smoke over committed
    fixtures -- module decoded, instruction count > 0, function
    defs listed.
  - `tests/disasm_corrupt.rs` (18 tests): one test per typed error:
    truncated operand, opcode past table, arity overrun, out-of-range
    string/literal/lambda index, non-label instruction before first
    `func_info`, etc.
- **Actual inline test modules**:
  - `src/operand.rs` (29 tests): size-encoding boundary cases for all
    operand tag families (4-bit, 11-bit, multi-byte, `n==7` nested-
    length); extended-tag decoding; `i`-tag `i64`/`BigInteger` boundary
    at exactly `i64::MAX` and beyond; z-tag list decoding.
  - `src/types.rs` (9 tests): `Operand` variant construction and
    accessor correctness; `Instruction` display; `Label` ordering.
  - `src/opcodes.rs` (3 tests): opcode table coverage assertions --
    all 191 OTP-29 opcodes present, deprecated-opcode name lookups.
- **Severity**: drift (64 tests across 6 locations undocumented; the
  `src/operand.rs` tests are especially significant: they cover the
  exact `i64`/`BigInteger` boundary that the test strategy text
  describes as required but whose file is not named).
- **Resolution**: Extend the test strategy with per-file bullets naming
  all three external test files and all three inline test modules, with
  approximate counts.

No `#[ignore]`. Oracle discipline correct. No fabricated stubs.

### erly-beam-diff

**Finding 7: Test strategy names both proptest files by path but omits
`tests/realfixture.rs` (4 tests) and three inline test modules
(52 tests).**

- **Test strategy** (`docs/crates/erly-beam-diff.md`, lines 391-417):
  three bullets (unit tests, real-fixture diff tests, property tests).
  The property tests bullet names `tests/proptest_diff_self_empty.rs`
  and `tests/proptest_diff_symmetry.rs` explicitly. The "real-fixture
  diff tests" bullet describes the intent without naming
  `tests/realfixture.rs`.
- **Unmentioned external file**:
  - `tests/realfixture.rs` (4 tests): decodes committed BEAM pairs via
    `erly-beam-format`, runs `from_parsed_beam` on each side, calls
    `diff_modules`, and asserts on `ModuleDiff` field shapes --
    empty-diff for identity pair; expected `exports.added`,
    `callbacks.added`, `attribute_values.changed` for the delta pair.
    This is the only test that exercises the full `from_parsed_beam` ->
    `diff_modules` pipeline with real OTP-produced bytes.
- **Unmentioned inline test modules**:
  - `src/diff.rs` (29 tests): per-axis empty-diff, add-only, remove-
    only, both-sides-changed tests for all six diff axes (exports,
    imports, attributes, behaviours, compile_info, absform sub-diffs).
    The "unit tests" bullet in the strategy maps to these but does not
    name the file.
  - `src/build.rs` (20 tests): `from_parsed_beam` field-extraction
    tests; `CompiledModule` construction from committed fixtures.
  - `src/error.rs` (3 tests): per-`BeamDiffError` variant
    construction and display.
- **Severity**: drift (the real-fixture test is the primary end-to-end
  validation for the real BEAM pair path and is entirely absent from
  the test strategy; 56 inline tests are also unmentioned).
- **Resolution**: (1) Name `tests/realfixture.rs` (4 tests) in the
  test strategy's "Real-fixture diff tests" bullet. (2) Add file
  references for `src/diff.rs` (29 tests), `src/build.rs` (20 tests),
  and `src/error.rs` (3 tests) in the "Unit tests" bullet.

No `#[ignore]`. Oracle posture (ADR 0008 N/A, upstream oracle via
`erly-beam-format`) correctly stated. No fabricated stubs.

### erly-types-stdlib

**Finding 8: Test strategy names `tests/lookup.rs` but omits
`tests/resolution.rs` (5 tests) and inline tests in `src/template.rs`
(3 tests).**

- **Test strategy** (`docs/crates/erly-types-stdlib.md`, lines
  318-358): three bullets (generation round-trip / xtask gate, lookup
  tests, completeness gate). The lookup-tests bullet names
  `tests/lookup.rs` explicitly. There is no mention of
  `tests/resolution.rs` or `src/template.rs`.
- **Unmentioned external file**:
  - `tests/resolution.rs` (5 tests): covers the two type-reference
    emission paths introduced in the `maps` fan-out:
    (1) transparent alias resolution (`maps:iterator/2` references a
    transparent local `-type iterator_order(Key)` that resolves through
    its body, verified against `lib/stdlib/src/maps.erl`);
    (2) opaque nominal isolation (`maps:iterator/1` returns an opaque
    `iterator(Key, Value)` that stays nominal outside the defining
    module per D-OPAQUE-VIEW). These tests are distinct from lookup.rs
    in that they verify the *resolution* contract, not just that
    signatures are registered and buildable.
- **Unmentioned inline tests**:
  - `src/template.rs` (3 tests): `fresh_ctx()` resolves stdlib aliases
    (verifies the pre-registered alias bodies are present); two forks
    of `fresh_ctx()` are independent (body tables diverge after fork);
    `fresh_ctx_with_widening` overrides the widening params correctly.
- **DoD** (line 224) says: "a test asserts a referencing signature sees
  through its alias after registration" -- this maps exactly to
  `tests/resolution.rs`, but the DoD uses the description without
  naming the file.
- **Severity**: drift (`tests/resolution.rs` covers the opaque/
  transparent distinction -- a correctness-critical invariant of the
  type-reference emission system -- but is absent from both the DoD
  test-file listing and the test strategy; the 3 template.rs inline
  tests are also absent).
- **Resolution**: (1) Add a test strategy bullet: "Type-reference
  resolution tests (`tests/resolution.rs`, 5 tests): transparent alias
  resolution through `maps:iterator_order(Key)` body (verified against
  `lib/stdlib/src/maps.erl`); opaque nominal isolation for
  `maps:iterator(Key, Value)` per D-OPAQUE-VIEW." (2) Add a bullet for
  inline tests in `src/template.rs` (3 tests). (3) Name
  `tests/resolution.rs` in the DoD's description of the alias-
  resolution assertion.

No `#[ignore]`. Generation round-trip gate correctly described. No
fabricated stubs.

### erly-spec-lower

**Finding 9: Test strategy describes per-form unit tests and body
resolution tests by content but omits the source files and counts;
56 inline tests across three source files are undocumented.**

- **Test strategy** (`docs/crates/erly-spec-lower.md`, lines 247-261):
  four bullets (real-fixture lowering, per-form unit tests, body
  resolution, fallback). `tests/realfixture.rs` is named in the first
  bullet (line 253). The remaining three bullets describe the test
  content without naming the source files that carry them.
- **Inline tests**:
  - `src/lower.rs` (34 tests): per-`TypeExpr` variant lowering to
    lattice shapes -- unions, ranges, maps (required/optional), records
    lowering to `tuple()`, funs, bounded funs with constraints,
    user/remote types, type vars, empty union / `none()`, `any()`.
  - `src/spec_db.rs` (20 tests): `SpecDb` construction from
    hand-built `Form` values; spec/type/callback insertion; forward-
    ref resolution; recursive type registration without diverging;
    opaque-vs-transparent distinction inside vs outside the defining
    module. These carry the "body resolution" content the test strategy
    describes.
  - `src/scope.rs` (2 tests): scope lookup for registered vs
    unregistered types.
- **Severity**: drift (56 inline tests for the lowering core -- the
  primary correctness surface of this crate -- are unlocated in the
  test strategy; a reader auditing the "per-form unit tests" and
  "body resolution" bullets cannot find the tests without searching
  the source tree).
- **Resolution**: Extend the test strategy bullets with explicit source
  file references: "per-form unit tests (`src/lower.rs`, 34 tests)",
  "body resolution (`src/spec_db.rs`, 20 tests)", "scope lookup
  (`src/scope.rs`, 2 tests)."

No `#[ignore]`. Oracle posture (ADR 0008 N/A) correctly documented and
explained. No fabricated stubs.

### erly-edoc

**Finding 10: Test strategy describes `tests/realfixture.rs` as "assert
section count + spot-check known-tag presence" but the file ships
27 individual named tests.**

- **Test strategy** (`docs/crates/erly-edoc.md`, lines 336-338):
  "Real fixtures (`tests/realfixture.rs`): two committed `.erl` files;
  assert section count + spot-check known-tag presence + assert no
  parse failures."
- **Actual test file**: `tests/realfixture.rs` (27 `#[test]`
  functions), covering:
  - `comprehensive_edoc.erl`: 15 individual tests -- section-count
    floor, triple-percent-banner exclusion, per-tag presence for every
    documented tag name (@doc, @deprecated, @equiv, @private, @todo,
    @spec, @param, @returns, @return alias normalisation, @throws,
    @hidden, @see, @author, @since, @version, @made_up Unknown, bare
    TODO shorthand), total-tag-count assertion.
  - `simple_edoc.erl`: 12 individual tests -- triple-percent banner
    exclusion, @doc presence, @return alias normalisation, uppercase
    @TODO alias normalisation, Unknown tag, @spec, @param, and
    additional edge-case assertions.
- The strategy description ("section count + spot-check") is a
  significant understatement: 27 individual per-tag presence tests
  span every documented tag name in both fixtures.
- **Severity**: drift (scope-doc framing omits the 27 individual test
  functions; a reader evaluating tag-coverage completeness from the
  test strategy alone would conclude only a count check and a couple of
  spot-checks exist).
- **Resolution**: Replace the "assert section count + spot-check
  known-tag presence" phrase with: "(27 tests): per-tag presence for
  every recognised and Unknown tag name against `comprehensive_edoc.erl`
  (15 tests); banner exclusion, alias normalisation, and tag-vocabulary
  spot-checks against `simple_edoc.erl` (12 tests)."

No `#[ignore]`. Oracle posture correctly documented (ADR 0008 N/A
explained; ADR 0010 N/A explained). No fabricated stubs. Probe tests
correctly located in `tests/scanning.rs` (4 tests) as the DoD states.

### erly-exdoc

**No findings.** Test surface is complete and correctly described:

- `tests/recognition.rs` (21 tests): attribute recognition, probe()
  tests (4 cases per ADR 0018 contract), edge cases.
- `tests/bodies.rs` (28 tests): per-body-variant shape assertions.
- `tests/positions.rs` (8 tests): `ByteRange` correctness for each
  attribute location.
- `tests/realfixture.rs` (17 tests): comprehensive and simple fixtures.
- Test strategy names all four files. Oracle posture correctly
  documented. No `#[ignore]`. No fabricated stubs.

### erly-core-erlang

**Finding 11: Test strategy does not name test files or give test
counts; three external test files (49 tests) and 32 inline tests in
`src/print.rs` are absent from the documented strategy.**

- **Test strategy** (`docs/crates/erly-core-erlang.md`, lines 445-464):
  four bullets (unit tests, real fixtures, differential oracle, no
  round-trip/fuzz) with no file names or counts.
- **DoD** (line 417) names `oracle.rs` in a DoD bullet and the scope
  doc body (line 276) names `tests/oracle.rs` in prose, but neither
  the DoD nor the test strategy mentions `tests/unit.rs`,
  `tests/realfixture.rs`, or `src/print.rs`.
- **Actual test locations**:
  - `tests/oracle.rs` (20 tests): one test per curated fixture (arith,
    case_expr, funs, try_catch, binary, map, receive_block, plus
    thirteen more including named c_record / c_opaque shapes); each
    asserts module name, exports, and per-cerl-node structural
    sentinels.
  - `tests/unit.rs` (28 tests): per-cerl-record happy-path decode
    tests via `from_term`; per-`CoreErlangError` variant reachability;
    c_record / c_record_pair / c_opaque coverage (only reachable here
    since `no_copt` suppresses these in oracle fixtures).
  - `tests/realfixture.rs` (1 test): iterates the full oracle-output
    directory, runs `from_term` on each ETF blob, asserts `min_exports`
    and `min_defs` per a static fixture table. Complements oracle.rs
    (which probes structural sentinels per fixture) with a
    completeness-style assertion.
  - `src/print.rs` (32 tests): `render` correctness tests for each
    cerl node variant; CVar / CAtom / CLit display; tuple rendering;
    list rendering; fun / letrec / apply; try/catch; module-level
    render round-trip over a minimal constructed `Module`. These are
    the primary correctness tests for the `render` function -- the only
    tests that exercise `render` directly -- and are entirely absent
    from the test strategy.
- **Severity**: drift (the 32 inline tests for `render` are the entire
  coverage for a declared public function; absent from both the test
  strategy and the DoD; a reader checking that `render` is tested
  would find nothing in the scope doc pointing to `src/print.rs`).
- **Resolution**: Extend the test strategy with per-location bullets:
  "Inline `render` tests (`src/print.rs`, 32 tests): per-cerl-node
  rendering correctness; module-level `render` round-trip." Also add
  file references for `tests/unit.rs` (28 tests, including the
  c_record / c_opaque paths absent from oracle fixtures) and
  `tests/realfixture.rs` (1 completeness-sweep test).

No `#[ignore]`. ADR 0008 oracle discipline correct. No fabricated stubs.

## Cross-crate pattern: probe.rs absent from test strategy

Finding 3 (erly-trace-events) repeats the structural gap documented in
batches 6-7: `tests/probe.rs` exercises the ADR 0018 `probe()` function
but the test strategy section does not name or count the file.

The pattern is now confirmed across 8 format crates spanning batches
6-8: erly-boot-script, erly-ets-snapshot, erly-cprof, erly-dets,
erly-disk-log, erly-gleam-cache, erly-erl-term, erly-trace-events.
The fix in each case is the same probe-test strategy bullet.

Note: erly-instrument and erly-core-erlang correctly have no
`tests/probe.rs` -- instrument outputs are plain ETF (no
file-format detection role) and core-erlang ETF has the same posture.
These omissions are by design, not gaps.

## Summary

| Severity | Count |
|----------|-------|
| Blocker  | 0     |
| Drift    | 10    |
| Cosmetic | 0     |

**Drift findings:**

1. `erly-instrument` -- test strategy omits all filenames and counts
   (2 test files, 34 tests total).

2. `erly-instrument-blocking` -- test strategy omits all filenames and
   counts (5 external test files + 3 inline test modules, 70 tests
   total).

3. `erly-trace-events` -- `tests/probe.rs` (16 tests, ADR 0018
   obligations) absent from test strategy.

4. `erly-trace-blocking` -- test strategy omits all filenames and
   counts (6 external test files + 3 inline test modules, 56 tests
   total).

5. `erly-mnesia` -- inline tests in `src/cstruct.rs` (22 tests for
   `dominant_storage` precedence rules and `storage_for_node`
   classification) absent from test strategy.

6. `erly-beam-disasm` -- test strategy omits all filenames and counts
   (3 external test files + 3 inline test modules, 64 tests total;
   the `src/operand.rs` inline tests are the ones the strategy text
   describes as required but does not locate).

7. `erly-beam-diff` -- test strategy names proptest files but omits
   `tests/realfixture.rs` (4 tests, the only end-to-end BEAM-pair
   pipeline test) and 3 inline test modules (52 tests).

8. `erly-types-stdlib` -- `tests/resolution.rs` (5 tests for
   opaque/transparent type-reference resolution) absent from both
   test strategy and DoD; `src/template.rs` inline tests (3 tests)
   also absent.

9. `erly-spec-lower` -- test strategy describes per-form unit tests and
   body resolution by content but omits source files and counts
   (56 inline tests across 3 source files undocumented).

10. `erly-edoc` -- test strategy describes `tests/realfixture.rs` as
    "section count + spot-check" but 27 individual named tests (one per
    documented tag name in both fixtures) ship.

**One clean crate:**

- `erly-exdoc` -- test surface complete and correctly described across
  all four test files.

## Cross-cutting observations

**Strong positives:**

- No `#[ignore]` attributes in any of the 12 crates. Self-skip
  discipline is uniformly correct: `erly-instrument-blocking` and
  `erly-trace-blocking` use `OtpFixture::start(...) -> Option` returning
  `None` when the OTP toolchain is absent.
- Oracle discipline is correct throughout: ADR 0008 oracles present for
  every format/protocol crate (erly-instrument, erly-beam-disasm,
  erly-mnesia, erly-core-erlang); ADR 0016 carve-out correctly
  documented for blocking clients (erly-instrument-blocking,
  erly-trace-blocking); ADR 0008 N/A postures correctly documented
  with reasoning for erly-spec-lower, erly-beam-diff, erly-edoc,
  erly-exdoc.
- No fabricated stubs in any crate.
- `erly-trace-events`' streaming-resync iterator tests (ADR 0020) are
  correctly located at `tests/streaming_resync.rs` and named in the DoD;
  the only gap is the probe.rs bullet.

**Scope-doc maintenance gap (pattern continues from batches 2-7):**

Nine of ten findings are scope-doc text lagging implementation. The
dominant sub-patterns in this batch:
- Test strategy written at a description level without committing to
  filenames or counts: all four of the phase-9.5 blocking/codec crates
  (instrument, instrument-blocking, trace-blocking, beam-disasm) have
  this pattern. These crates appear to share a common template that
  names test *categories* without locating the files that carry them.
- Inline tests in source files absent from test strategy: 5 of 12
  crates (instrument-blocking, trace-blocking, mnesia, beam-disasm,
  beam-diff, spec-lower, core-erlang).
- The probe.rs gap continues: 8 format crates across batches 6-8 now
  have the same missing test-strategy bullet for their ADR 0018 test
  file.
- `erly-core-erlang`'s render tests stand out: `src/print.rs` (32
  tests) is the entire coverage for the declared `render` public API
  and is visible neither in the DoD nor the test strategy.
