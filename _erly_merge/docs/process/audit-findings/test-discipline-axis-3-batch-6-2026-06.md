# Test-discipline sweep -- axis-3 batch 6, 2026-06

Twelve-crate slice: identity / rendering / format / parser families not covered
by batches 1-5. Continues from batch 1 (etf, node-blocking, erldist-blocking,
supervisor-blocking, cluster-mutate, eprof-blocking, fprof-blocking,
cover-blocking, cluster, types, app-runtime-blocking, rpc), batch 2
(erldist-tls-blocking, erldist sans-io, rpc-blocking, rpc-tokio, otp-harness,
supervisor sans-io, genserver-blocking, cluster-fanout, dist-pool-blocking,
erldist-tokio, erldist-tls-tokio, anchor), batch 3 (tokio-runtime tier),
batch 4 (BIF codec + blocking/tokio live clients + msacc oracle), and batch 5
(host-core crates + format/parser families).

## Slice

erly-symbols, erly-epmd, erly-epmd-blocking, erly-epmd-tokio, erly-cookie,
erly-dialect, erly-childspec, erly-app-resource, erly-boot-script, erly-config,
erly-source, erly-spec.

## Methodology

Same as batches 1-5:

1. Listed all test files (`find crates/<name>/tests -name "*.rs"`) and
   source files containing `#[cfg(test)]` blocks.
2. Scanned for `#[ignore]` attributes -- both bare and annotated.
3. Checked self-skip discipline: realotp / live tests should use an
   availability probe returning early (not `#[ignore]`).
4. Verified round-trip property tests exist for encode/decode pairs where
   claimed or expected.
5. Verified oracle coverage (ADR 0008) for format/protocol crates.
6. Checked for fabricated stub returns.
7. Verified scope-doc DoD and test-strategy claims match what ships in
   the test files, including file names and test counts.
8. Spot-checked lifecycle and wire-encoding tests for coverage gaps.

## Findings

### erly-symbols

**Finding 1: Test strategy names only two oracle files and describes
property-test targets by description; five external test files and 46 inline
tests ship without any filename reference in the scope doc.**

- **Scope doc test strategy** (`docs/crates/erly-symbols.md`, lines 337-383)
  names `tests/atom_oracle.rs` and `tests/elixir_module_oracle.rs` and
  describes property-test targets by description (latin-1 round-trip, UTF-8
  round-trip, ModuleRef round-trip, NodeName). It does not name or count:
  - `tests/atom_props.rs` (11 tests, 5 proptest! blocks): the actual
    latin-1 / UTF-8 / NodeName property-test file.
  - `tests/atom_realfixture.rs` (2 tests): interns every atom from a
    committed real BEAM atom table.
  - `tests/identity_props.rs` (56 tests, 6 proptest! blocks): `Pid`,
    `Port`, `Ref`, `NodeName`, `FunctionRef`, `TypeRef` constructor-
    accessor round-trips; `Ref` trailing-zero normalisation; `Ref` ids-
    length invariants; `Ord` stability; `BTreeMap`/`BTreeSet` membership.
  - `tests/module_ref_props.rs` (20 tests, 9 proptest! blocks): `ModuleRef`
    encode/decode round-trip across Erlang / Elixir / Gleam; edge cases
    including bare `Elixir`, double-prefix, long-Elixir / long-Gleam
    `TooLong` paths.
  - `tests/monitor_target.rs` (7 tests): `MonitorTarget` variant
    construction, equality, and accessor correctness.
  - `tests/serde_roundtrip.rs` (9 tests): `Atom`, `NodeName`, `Pid`,
    `Port`, `Ref`, `MonitorTarget` serde feature round-trips.
  - Inline tests in 5 source files (46 total): `atom_quoting.rs` (19),
    `function_ref.rs` (10), `mfa.rs` (9), `type_ref.rs` (7),
    `node_name.rs` (1).
- **DoD** mentions round-trip properties and real-fixture tests broadly but
  does not name the files that carry them.
- **Coverage quality**: all tests are correctly implemented. The gap is
  documentation only.
- **Severity**: drift (test strategy and DoD describe the discipline in
  outline but omit all filenames and counts; a reader checking test coverage
  cannot verify the scope doc without reading the source tree).
- **Resolution**: Extend the test strategy section with per-file bullets
  naming `atom_props.rs`, `atom_realfixture.rs`, `identity_props.rs`,
  `module_ref_props.rs`, `monitor_target.rs`, `serde_roundtrip.rs`, and
  the 5 inline test locations with approximate test counts.

No `#[ignore]`. Oracle discipline correct (two committed TOML files, two
oracle test files). No fabricated stubs.

### erly-epmd

**Finding 2: Internal contradiction in the test strategy -- the "Differential
oracle" bullet lists a non-empty-extra PORT2_RESP scenario as covered, but the
scope doc's own Out-of-scope section marks it deferred and the committed oracle
TOML has no such entry.**

- **Test strategy** (`docs/crates/erly-epmd.md`, lines 464-466) says:
  "non-empty `extra` echoed in `PORT2_RESP` (a node registered with a few
  bytes of `Extra`, exercising the trailing `extralen + extra` accounting at
  `epmd_srv.c:888-891`)" as one of the curated oracle cluster shapes.
- **Out-of-scope section** (line 349) says: "Oracle gap: `PORT2_RESP` with
  non-empty `extra`. The wire field is exercised by the unit tests but no
  oracle entry pins OTP-emitted `extra` bytes. Adding one requires extending
  the probe's pre-register helper; lands at the next regeneration cycle."
- **Open question 7** (line 531) repeats: "Oracle gap: `PORT2_RESP` with
  non-empty `extra`. Deferred."
- **Committed oracle** (`tests/fixtures/epmd_oracle.toml`): no entry with
  non-empty extra. The unit tests that exercise the extra field (`epmd_unit.rs`)
  assert `extra.is_empty()` for the oracle entries that do exist (lines 154,
  308 in `oracle.rs`).
- **Impact**: The test strategy section gives a false impression that the
  non-empty extra path is OTP-differentially validated. It is exercised only
  by the unit test's local wire assembler, not against a real EPMD.
- **Severity**: drift (test strategy overclaims oracle coverage; the deferred
  section is the accurate description; a reader trusting the test strategy
  section would believe the oracle is complete when it is not).
- **Resolution**: Remove "non-empty `extra` echoed in `PORT2_RESP`" from the
  test strategy's oracle scenario list and add it to the "not yet covered by
  oracle" note that already exists in the deferred section. The test strategy
  oracle scenario list should reflect only what `epmd_oracle.toml` actually
  contains: empty-cluster names, single-node port_please found/notfound,
  multi-node names, long-name node, kill OK/NO.

No `#[ignore]`. Round-trip property tests (6 proptest cases) cover the
response-decode path correctly. No fabricated stubs.

### erly-epmd-blocking

**Finding 3: Scope doc claims realotp.rs uses `#[ignore]`-gating; the actual
code uses an `epmd_available()` self-skip (early return, no `#[ignore]`).**

- **DoD** (`docs/crates/erly-epmd-blocking.md`, line 386): "The test is
  `#[ignore]`-gated by default if the toolchain is unavailable so contributors
  without OTP get green local gates."
- **Test strategy** (line 452): "`tests/realotp.rs` -- `#[ignore]` by
  default; when run with `cargo test -p erly-epmd-blocking --test realotp --
  --ignored` it spins up an `epmd`..."
- **Actual code** (`crates/erly-epmd-blocking/tests/realotp.rs`, lines
  134-158): an `epmd_available()` function probes for the `epmd` binary; each
  test calls `if !epmd_available() { return; }` on entry. The file header
  comment on line 3 says "Tests self-skip via `OtpFixture::start` returning
  `None`" -- which is also wrong (neither `OtpFixture::start` nor
  `#[ignore]` is used; the mechanism is the inline `epmd_available()` early
  return).
- **Verified**: `grep -rn "#\[ignore"` returns zero results for this crate.
  The 2-test file has no `#[ignore]` attribute anywhere.
- **Severity**: drift (scope doc's stated invocation sequence -- `-- --ignored`
  flag -- does not apply to these tests; a contributor following the scope doc
  to run the integration tests would use the wrong command and the tests would
  not be filtered as described).
- **Resolution**: In the DoD and test strategy, replace the `#[ignore]`
  description with: "Self-skip via inline `epmd_available()` probe; tests
  return early (pass without running) when `epmd` is absent from PATH. Run
  with `cargo test -p erly-epmd-blocking --test realotp`; no `--ignored` flag
  needed." Also fix the file header comment on line 3 from "OtpFixture::start
  returning None" to "inline `epmd_available()` early return".

No other findings. Unit test discipline is correct: `tests/unit.rs` (41 tests)
uses in-process scripted byte emitters. ADR 0016 oracle carve-out posture
correctly stated. No fabricated stubs.

### erly-epmd-tokio

**No findings.** Test surface matches the scope doc description:

- `tests/unit.rs` (26 tests, 23 `#[tokio::test]` + 3 `#[test]`): in-process
  scripted-EPMD harness covering all happy paths and error paths. The scope
  doc does not claim a specific count; "all happy paths and error paths" is
  accurate.
- `tests/realotp.rs` (4 `#[tokio::test]`): full lifecycle, port_please
  not-found, empty names, kill-refused-with-node. Uses `epmd_available()`
  self-skip (correct discipline, no `#[ignore]`).
- ADR 0016 adapter-crate carve-out correctly stated; no committed oracle
  files. No `#[ignore]`. No fabricated stubs.

### erly-cookie

**No findings.** Test surface is complete and correctly described:

- `tests/cookie_unit.rs` (25 tests): unit tests plus permission tests
  (`#[cfg(unix)]`-gated), creation tests, `ensure_default` tests, and
  permission-mode boundary cases.
- `tests/cookie_oracle.rs` (1 test): ADR 0008 differential oracle asserts
  our cookie validation outcome matches OTP's `check_cookie` /
  `check_attributes` logic for each curated input.
- Committed `tests/fixtures/cookie_oracle.toml`. Oracle generation via
  `cargo xtask gen-cookie-oracle` described accurately.
- Test strategy correctly describes "Real fixtures staged at runtime via
  tempfile" (no committed fixture files with mode bits; oracle TOML is
  committed). No `#[ignore]`. No fabricated stubs.

### erly-dialect

**Finding 4: Test strategy says "Five integration test files"; there are six.**

- **Scope doc** (`docs/crates/erly-dialect.md`, line 246): "Five integration
  test files in `crates/erly-dialect/tests/`, each covering one axis:
  `erlang_render.rs`, `elixir_render.rs`, `gleam_render.rs` (all three
  dialects' rendering rules with explicit expected strings), `depth_cap.rs`
  (truncation at `MAX_TERM_DEPTH`), `from_str.rs` (round-trip through
  `FromStr` + `Display`), `serde_roundtrip.rs` (serde feature)."
- **Actual**: The sentence says "Five" but then lists six files. All six exist
  and are exercised: `erlang_render.rs` (56 tests), `elixir_render.rs`
  (48 tests), `gleam_render.rs` (27 tests), `depth_cap.rs` (7 tests),
  `from_str.rs` (9 tests), `serde_roundtrip.rs` (5 tests). Total: 152 tests.
- **Severity**: cosmetic (the list is correct; only the count word "Five" is
  wrong).
- **Resolution**: Change "Five integration test files" to "Six integration
  test files".

No `#[ignore]`. No oracle (correct: rendering is pure computation over typed
values; ADR 0008 N/A is documented). No fabricated stubs.

### erly-childspec

**Finding 5: Test strategy does not mention inline unit tests in
`src/extract.rs` (6 tests covering `Shutdown` type edge cases).**

- **Test strategy** (`docs/crates/erly-childspec.md`, lines 288-318): covers
  real fixtures via ADR 0010 inheritance and OTP-defaults coverage. No
  mention of inline tests.
- **Code**: `crates/erly-childspec/src/extract.rs` contains a `#[cfg(test)]`
  module (line 851) with 6 `#[test]` functions:
  `shutdown_accepts_small_integer`, `shutdown_accepts_positive_integer`,
  `shutdown_rejects_negative_integer`,
  `shutdown_accepts_positive_bigint_fitting_u64`,
  `shutdown_rejects_negative_bigint`,
  `shutdown_rejects_bigint_exceeding_u64`. These pin the `Shutdown::Timeout`
  boundary conditions (OTP's `infinity` / `brutal_kill` / millisecond u64
  range, including BigInt overflow paths) that real-fixture tests do not
  reach because OTP source files use named timeout constants, not
  boundary integers.
- **Severity**: drift (meaningful edge-case coverage absent from the test
  strategy; a reader auditing test coverage would miss these 6 tests).
- **Resolution**: Add a test strategy bullet: "Inline unit tests in
  `src/extract.rs` (6 tests): `Shutdown` type boundary cases -- small
  integer, positive integer, negative integer rejection, BigInt fitting
  u64, BigInt overflow rejection, negative BigInt rejection."

No `#[ignore]`. ADR 0010 inheritance posture correctly stated. No fabricated
stubs.

### erly-app-resource

**Finding 6: Test strategy says "Five committed .app.src files"; eight files
exist (including `full_properties.app.src` which is exercised by a test but
not listed in the DoD fixture table).**

- **Test strategy** (`docs/crates/erly-app-resource.md`, line 366): "Five
  committed `.app.src` files exercising the OTP corpus."
- **DoD fixture list** (lines 305-325): enumerates 7 fixture files: `kernel`,
  `stdlib`, `sasl`, `runtime_tools`, `minimal_invalid`, `rebar3_style`,
  `rebar3_cmd_vsn`. Note that `minimal_invalid.app.src` is a hand-crafted
  error-case fixture.
- **Actual fixtures directory**: 8 files -- the DoD's 7 plus
  `full_properties.app.src`, a synthetic fixture exercising all typed
  fields. The `tests/realfixture.rs` test
  `full_properties_fixture_exercises_all_typed_fields` (line 205) reads
  and validates it explicitly.
- **Test count**: 11 tests in `tests/realfixture.rs` (confirmed by grep).
- **Gap**: `full_properties.app.src` is committed, exercised, and materially
  useful (it is the only fixture that exercises all typed optional fields
  together), but is absent from both the test strategy count ("Five") and the
  DoD fixture table.
- **Severity**: drift (test strategy count understates by 3+ and the DoD
  fixture table omits `full_properties.app.src`).
- **Resolution**: (1) Update test strategy "Five committed .app.src files"
  to "Eight committed `.app.src` files." (2) Add `full_properties.app.src`
  to the DoD fixture table with description: "synthetic; exercises all typed
  optional fields (`start_phases`, `mod`, `included_applications`,
  `env`, `registered`)." (3) Confirm the DoD fixture count statement at line
  334 ("All five gates green" -- unrelated to fixture count) does not
  need changing.

No `#[ignore]`. ADR 0010 oracle posture correctly stated. Round-trip property
test (2 proptest cases) present. No fabricated stubs.

### erly-boot-script

**Finding 7: DoD and test strategy both omit `tests/probe.rs` (22 tests),
which covers the ADR 0018 `probe()` function declared in the crate's public
API.**

- **Test strategy** (`docs/crates/erly-boot-script.md`, lines 341-367):
  names `tests/decoding.rs`, `tests/encoding.rs`, `tests/round_trip.rs`,
  `tests/realfixture.rs`, `tests/proptest_round_trip.rs`. The file
  `tests/probe.rs` is not mentioned.
- **DoD** (lines 265-314): enumerates all the above test categories but
  makes no mention of probe tests.
- **Code**: `crates/erly-boot-script/tests/probe.rs` (22 `#[test]`
  functions): covers the ADR 0018 `probe()` function -- positive case for
  `.boot` bytes, negative cases for 20 other byte shapes (ETF term, BEAM
  file, plain ETF LIST, nil, atom-only, various short/truncated inputs), and
  empty-input edge case.
- **Public API**: `pub fn probe(bytes: &[u8]) -> bool` is declared in the
  scope doc public API surface (line 70) with an ADR 0018 citation; the scope
  doc just never connects it to the test file that covers it.
- **Severity**: drift (probe() is a declared in-scope API function with ADR
  0018 obligations; its test file is a meaningful 22-test suite that is
  absent from both the DoD and the test strategy).
- **Resolution**: Add a test strategy bullet: "ADR 0018 probe tests
  (`tests/probe.rs`, 22 tests): positive case for real `.boot` bytes;
  negative cases for 20 format families (plain ETF term, BEAM file, ETF
  nil, short truncations, etc.); empty-input edge case." Also add a DoD
  bullet: "ADR 0018 probe function tested via `tests/probe.rs` with positive
  and mutual-exclusion negative cases."

No `#[ignore]`. Oracle posture correctly stated (ADR 0010 view-crate
inheritance). Round-trip property test (1 proptest! block) present.
No fabricated stubs.

### erly-config

**No findings.** Test surface is correctly described:

- `tests/realfixture.rs` (4 tests): one per committed fixture file --
  sys-empty, sys-typical, sys-with-include, vmargs-typical.
- `tests/properties.rs` (3 tests, 1 proptest! block): structural round-trip
  for both sys.config and vm.args parsers.
- Inline tests: `src/sys_config.rs` (22 tests, per-error-variant +
  happy-path) and `src/vm_args.rs` (17 tests, per-error-variant + happy-
  path). The test strategy says "Unit tests: per-error-variant tests for both
  `SysConfigError` and `VmArgsError`" without specifying inline location;
  this is acceptable (the description is accurate).
- Fixture count: 4 files match the DoD's "at minimum four". Oracle posture
  (ADR 0010 inheritance) correctly stated. No `#[ignore]`. No fabricated
  stubs.

### erly-source

**Finding 8: Test strategy does not mention `tests/error_snippet.rs`
(3 tests) or `tests/incremental.rs` (1 test), and does not mention inline
tests in `src/cst.rs` (3 tests).**

- **Test strategy** (`docs/crates/erly-source.md`, lines 306-326): describes
  unit tests (LineMap, Language detection), real fixtures (nine files, 3 per
  language), round-trip property tests, and determinism property tests. File
  names are not enumerated, but the described categories map to
  `tests/line_map.rs`, `tests/language_detect.rs`, `tests/parse_smoke.rs`,
  `tests/roundtrip.rs`, `tests/determinism.rs`.
- **Unmentioned tests**:
  - `tests/error_snippet.rs` (3 tests): asserts that `ParseError::message`
    does not panic when the error node text contains a multi-byte UTF-8
    sequence whose codepoint boundary falls near the 40-byte truncation
    limit. This is a safety guard for a non-obvious panic path; it is not
    covered by the fixture-based tests (which use syntactically-clean
    source).
  - `tests/incremental.rs` (1 test): verifies `parse_with_options` with
    a prior-tree re-parse: edit "-module(m). ... f() -> 1." to "f() -> 2."
    and assert structural correctness. `parse_with_options` is declared in
    the scope public API (line 63) but its test is absent from the strategy.
  - `src/cst.rs` inline tests (3 tests): `hash_kind` non-zero invariant,
    `hash_kind` stability, `SyntaxKind` rowan round-trip.
- **Severity**: drift for `error_snippet.rs` and `incremental.rs` (both
  exercise public API and non-obvious paths); cosmetic for the `cst.rs`
  inline tests (internal hash invariant, relevant but not tied to a
  public-API contract).
- **Resolution**: Add bullets to the DoD/test strategy:
  (1) "Safety tests (`tests/error_snippet.rs`, 3 tests): `ParseError::message`
  safe truncation at UTF-8 codepoint boundaries -- covers the multi-byte
  character near the 40-byte truncation limit path."
  (2) "Incremental re-parse test (`tests/incremental.rs`, 1 test): verifies
  `parse_with_options(prev_tree)` produces a correct result after a source
  edit; exercises the `tree_sitter::Tree::edit` + incremental-parse API."

### erly-spec

**No findings.** Test surface is complete and correctly described:

- `tests/oracle.rs` (1 test): ADR 0008 differential oracle; hex-decodes
  `absform_etf_hex` from `tests/fixtures/spec_oracle.toml`, runs
  `erly_spec::from_forms`, computes structural fingerprint, asserts against
  the committed digest. Committed fixture exercises all seven form-kind
  variants.
- `tests/proptest_round_trip.rs` (2 tests, 1 proptest! block): printer
  idempotency via `print_type_expr` round-trip through a synthetic re-wrap.
  Scope doc correctly explains why the `print -> erl_parse -> from_forms`
  leg is deferred (requires invoking OTP's `erl_parse` at test time) and how
  the oracle fills that gap.
- Inline tests: `src/build.rs` (24 tests), `src/print.rs` (17 tests),
  `src/inhabitance.rs` (18 tests). DoD explicitly calls out "unit tests for
  hand-constructed forms covering every `TypeDeclKind` variant and every
  `SpecError` variant" and "unit tests covering: direct self-reference,
  mutual recursion, ..." -- these map correctly to the inline tests even
  though specific files are not named.
- No `#[ignore]`. Oracle posture correctly stated (ADR 0008 "owns" column;
  ADR 0010 inheritance is explicitly declined). No fabricated stubs.

## Summary

| Severity | Count |
|----------|-------|
| Blocker  | 0     |
| Drift    | 7     |
| Cosmetic | 1     |

**Drift findings:**

1. `erly-symbols` -- test strategy omits all test filenames and counts.
   Five external test files (identity_props.rs, module_ref_props.rs,
   monitor_target.rs, serde_roundtrip.rs, atom_realfixture.rs; 93 tests
   total) and 46 inline tests in 5 source files are absent from the test
   strategy and DoD sections.

2. `erly-epmd` -- test strategy's oracle scenario list includes
   "non-empty extra echoed in PORT2_RESP" as covered; the committed
   epmd_oracle.toml has no such entry; the deferred section of the same
   scope doc accurately says it is deferred. Internal contradiction.

3. `erly-epmd-blocking` -- DoD and test strategy both describe realotp.rs
   as `#[ignore]`-gated requiring `-- --ignored` to run; actual code uses
   an inline `epmd_available()` early return with no `#[ignore]` anywhere.

4. `erly-childspec` -- inline unit tests in `src/extract.rs` (6 tests for
   `Shutdown` type edge cases including BigInt boundary paths) are absent
   from the test strategy.

5. `erly-app-resource` -- test strategy says "Five committed .app.src files";
   8 files exist; `full_properties.app.src` is committed, exercised by a
   dedicated test function, and absent from both the count and the DoD
   fixture table.

6. `erly-boot-script` -- `tests/probe.rs` (22 tests covering the ADR 0018
   `probe()` function) is absent from both the DoD and the test strategy,
   despite `probe()` being a declared in-scope public API function.

7. `erly-source` -- `tests/error_snippet.rs` (3 safety tests for UTF-8
   boundary panics in ParseError::message) and `tests/incremental.rs`
   (1 test for `parse_with_options`) are both absent from the test strategy.

**Cosmetic finding:**

8. `erly-dialect` -- test strategy says "Five integration test files" but
   lists six. Off-by-one in the count word; the list itself is complete.

## Cross-cutting patterns observed

**Strong positives:**

- `#[ignore]` is absent from all 12 crates. Self-skip discipline is correct
  throughout: `epmd_available()` early return for the EPMD adapter crates,
  inline `if !available() { return; }` for both blocking and tokio realotp
  test files.
- Protocol crates (`erly-epmd`, `erly-cookie`) have committed ADR 0008
  differential oracle files. Round-trip property tests exist for both.
  `erly-epmd`'s proptest suite is properly asymmetric (response-side only,
  with a clear explanation of why request-side round-trips are not possible
  within this crate boundary).
- Format/parser crates (`erly-app-resource`, `erly-boot-script`,
  `erly-config`, `erly-source`, `erly-spec`) all correctly cite the
  appropriate oracle posture: ADR 0010 view-crate inheritance for those
  projecting over an already-oracle-backed upstream type, and ADR 0008 own-
  oracle for `erly-spec` (which materialises defaults and validates shape
  constraints with bias risk not covered by inheriting `erly-erl-ast`'s
  oracle).
- `erly-spec`'s oracle fingerprint design is the strongest in this batch: a
  structural digest covering all five sections (`specs`, `types`,
  `callbacks`, `exported`, `optional`) sorted lexicographically, with the
  oracle capturing both absform hex AND the expected fingerprint. This makes
  the oracle test a real differential: it detects both decoder regressions
  (absform bytes -> wrong `SpecDb`) and printer/grouping regressions
  (right `SpecDb` -> wrong fingerprint), in one committed file.
- `erly-childspec`'s ADR 0010 inheritance is the cleanest example in the
  workspace of the view-crate rationale: the upstream `erly-core-erlang`
  oracle already validates the typed `Module` input; structural selection
  over a validated input requires only real-fixture coverage, not a separate
  differential. The 6 inline Shutdown-type edge-case tests that do exist are
  exactly the invariants the real-fixture corpus cannot reach (numeric
  boundary values, not named OTP constants).

**Scope-doc maintenance gap (pattern continues from batches 2-5):**

- Seven of the eight findings are scope-doc text lagging implementation.
  The dominant sub-patterns in this batch:
  - Test files added without updating the strategy section:
    `tests/probe.rs` in erly-boot-script, `tests/error_snippet.rs` and
    `tests/incremental.rs` in erly-source, `full_properties.app.src` in
    erly-app-resource, all of `tests/` except oracle files in erly-symbols.
  - Scope-doc written at a description level that does not commit to
    filenames or counts: erly-symbols, erly-config. These are less
    actionable for a coverage audit than the batch 5 style (which named
    files and counts).
  - An internal scope-doc contradiction: erly-epmd's test strategy and its
    own deferred section disagree on oracle coverage for the non-empty-extra
    scenario.
  - Stale invocation instructions: erly-epmd-blocking's DoD and test
    strategy describe `#[ignore]` mechanics that were superseded by the
    inline `epmd_available()` self-skip; a contributor following the scope
    doc would use the wrong `cargo test` invocation.

**No fabricated stubs, no BLOCKER findings, no missing oracle obligations
for format/protocol crates.**
