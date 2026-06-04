# Test-discipline sweep -- axis-3 batch 5, 2026-06

Twelve-crate slice: host-core crates + format/parser families not covered by
batches 1-4. Continues from batch 1 (etf, node-blocking, erldist-blocking,
supervisor-blocking, cluster-mutate, eprof-blocking, fprof-blocking,
cover-blocking, cluster, types, app-runtime-blocking, rpc), batch 2
(erldist-tls-blocking, erldist sans-io, rpc-blocking, rpc-tokio, otp-harness,
supervisor sans-io, genserver-blocking, cluster-fanout, dist-pool-blocking,
erldist-tokio, erldist-tls-tokio, anchor), batch 3 (tokio-runtime tier),
and batch 4 (BIF codec + blocking/tokio live clients + msacc oracle).

## Methodology

Same as batches 1-4:

1. Listed all test files (`find crates/<name>/tests -name "*.rs"`) and
   source files containing `#[cfg(test)]` blocks.
2. Scanned for `#[ignore]` attributes -- both bare and annotated.
3. Checked self-skip discipline: realotp / live tests should use
   `OtpFixture::start` returning `None` (or inline availability probes),
   not `#[ignore]`.
4. Verified round-trip property tests exist for encode/decode pairs where
   claimed or expected.
5. Verified oracle coverage (ADR 0008) for format/protocol crates.
6. Checked for fabricated stub returns.
7. Verified scope-doc DoD and test-strategy claims match what ships in
   the test files, including file names and test counts.
8. Spot-checked lifecycle and wire-encoding tests for coverage gaps.

## Findings

### erly-pg-host-core

**No findings.** Oracle discipline is complete and correct:

- `tests/oracle.rs` (2 tests): ADR 0008 differential oracle over
  `StubSubstrate`. Fixture `tests/fixtures/pg_host_oracle.toml` captured
  from a real two-node OTP 29 run (`xtask gen-pg-host-oracle`). Asserts
  overlay-membership cardinality matches OTP-B's `get_members` AND pins
  the exact pid set from the captured wire bytes.
- `tests/membership.rs` (16 tests), `tests/subscriptions.rs` (9 tests),
  `tests/peer_broadcast.rs` (14 tests): substrate-generic state-machine
  coverage, all driven over `StubSubstrate` (no concrete-Node dependency).
- `src/protocol.rs` inline tests (6 tests): encode-side wire-form guards
  for the `$gen_cast` wrapping invariant.
- No `#[ignore]`. Scope-doc test strategy names each file with correct
  test counts; all match.

### erly-global-host-core

**No findings.** Test surface matches the DoD claim exactly:

- `tests/cross_substrate.rs` (4 tests): register/whereis/send, dead-pid
  liveness gate, remote-pid routing, unknown-name error -- all driven over
  `StubSubstrate`. Scope doc DoD claims "4-test cross-substrate suite";
  actual count is 4.
- No differential oracle (correct: in-memory registry has no wire format;
  explained in the test strategy with ADR 0008 N/A justification).
- No `#[ignore]`. Test strategy section is accurate.

### erly-supervisor-host-core

**Finding 1: Test discipline section lists 4 cross_substrate scenarios; the
file has grown to 10 tests (F-0003 and F-0007 cases unmentioned).**

- **Test discipline section** (`docs/crates/erly-supervisor-host-core.md`,
  lines 474-478) enumerates four scenarios: `one_for_all` group restart,
  `request_terminate_child` + `escalate_in_flight` + DOWN-driven completion,
  the buffered-sibling-DOWN regression, and the idle-precondition guard.
- **Code**: `crates/erly-supervisor-host-core/tests/cross_substrate.rs`
  contains 10 `#[test]` functions. The four documented scenarios are present;
  six additional tests are not mentioned in the scope doc:
  - `terminate_permanent_child_retains_spec_as_not_running` (F-0003)
  - `terminate_non_running_permanent_child_retains_spec_and_cancels_restart`
    (F-0003 -- the pending-starts cleanup regression guard)
  - `register_ignored_child_retains_spec_for_non_temporary` (F-0007)
  - `register_ignored_child_drops_temporary_spec` (F-0007)
  - `apply_start_outcome_ignored_retains_non_temporary_spec_on_restart`
    (F-0007 restart path, non-temporary)
  - `apply_start_outcome_ignored_retains_transient_spec_on_restart`
    (F-0007 restart path, transient)
  Each test file has a function-level doc comment explaining its OTP source
  citation; the tests are correctly implemented. The scope doc was not updated
  when F-0003 and F-0007 scenarios were added.
- **Severity**: drift (scope-doc test discipline section understates
  coverage; no actual test gap).
- **Resolution**: Update the test discipline section to enumerate all 10
  scenarios, grouping by ticket: the original 4 (one_for_all, terminate +
  escalate, buffered-DOWN, idle-precondition), plus F-0003 (terminate on
  running vs non-running permanent child, pending-restart cancel), plus F-0007
  (register_ignored_child for permanent/temporary; apply_start_outcome Ignored
  on restart path for non-temporary/transient).

No other findings. `src/restart.rs` inline tests (4) and `src/host.rs` inline
tests (2 for `is_clean_shutdown` truth table) are correctly described in the
test discipline section. No `#[ignore]`.

### erly-file-host-core

**No findings.** Test surface is correct and complete:

- `tests/host_tests.rs` (35 tests): drives each request shape against a
  `tempfile`-backed root through `StubSubstrate`; includes round-trip
  assertions against `erly_file::parse_*_reply` for the three shapes
  the codec decodes. Inline source tests in `src/config.rs` (7),
  `src/encoding.rs` (7), `src/posix.rs` (12), `src/request.rs` (14)
  cover wire-encoding and POSIX-mapping per-item paths.
- Test strategy describes coverage by capability category rather than
  enumerating filenames; the description is accurate and no stale filename
  claims exist.
- Differential oracle deferred with explicit engineering reason (ADR 0036
  host-crate carve-out: real-OTP-as-client harness not yet available);
  codec round-trip pins the wire shape in the interim.
- No `#[ignore]`.

### erly-genserver-core

**Finding 2: DoD only mentions `tests/cross_substrate.rs`; the crate also
ships `tests/callback_dispatch.rs` (11 tests) which is not documented
anywhere in the scope doc.**

- **DoD** (`docs/crates/erly-genserver-core.md`, line 193): "[x] The
  cross-substrate genericity tests (`StubSubstrate` from
  `erly-node-substrate-conformance` driving `dispatch_event` +
  `apply_outcome`) live here (`tests/cross_substrate.rs`)."
- **Code**: `crates/erly-genserver-core/tests/` has two files:
  `cross_substrate.rs` (4 tests) and `callback_dispatch.rs` (11 tests).
  `cross_substrate.rs` drives `dispatch_event` + `apply_outcome` over a
  `StubSubstrate` as the DoD says. `callback_dispatch.rs` drives `GenServer`
  callback implementations (call/cast/info/sys/kill routing, `terminate`
  lifecycle, init teardown, Killed-mailbox forwarding) against pure trait
  dispatch without any node I/O. Neither the DoD nor the scope body mentions
  `tests/callback_dispatch.rs`.
- The tests are correctly implemented. The gap is documentation-only.
- **Severity**: drift (scope doc claims cross_substrate as the only test
  file; callback_dispatch.rs ships and is meaningful coverage).
- **Resolution**: Add a DoD bullet: `[x] Callback-dispatch unit tests
  (`tests/callback_dispatch.rs`, 11 tests): GenServer trait dispatch without
  node I/O -- call/cast/info/sys routing, terminate lifecycle, init teardown,
  Killed-mailbox forwarding.`

No other findings. No `#[ignore]`. No oracle (correct: dispatch logic has no
OTP wire format to differential against at the callback-routing tier; ADR 0008
N/A is explained in the scope body).

### erly-beam-format

**Finding 3: Test strategy omits `tests/probe.rs` (12 tests, ADR 0018 probe
coverage). Test strategy describes a three-fixture set but the oracle has four
fixtures; the fourth (`otp29_md5_chunks.beam`) is not mentioned in the test
strategy's real-fixtures bullet.**

- **`tests/probe.rs` omission**: The ADR 0018 probe function (`pub fn probe`)
  is declared in the Scope section of the scope doc (line 31) and the suite
  at `tests/probe.rs` has 12 tests -- positive real-fixture hit, negative for
  9 other format families (ETF, DETS, disk_log, Gleam cache, crashdump, eprof,
  cover_data, bloom_filter, appup), and empty-input edge case. None of these
  appear in the Test strategy section.
- **Oracle fixture gap**: The test strategy says "Real fixtures... covering an
  Erlang module (`test_simple.beam`), an Elixir module (`elixir_simple.beam`),
  a Gleam module (`cross_lang_calls_gleam.beam`), and an OTP-28 module
  (uncompressed `LitT`)." The `beam_oracle.toml` has four entries: those three
  plus `otp29_md5_chunks.beam` (OTP 29, `Recs` and `DbgB` significant chunks).
  The fourth fixture is not named in the test strategy section (though the scope
  body mentions OTP 29's `Recs`/`DbgB`/`Meta` chunk list at line 133).
- **Severity**: drift for both gaps (coverage exists and is correctly
  implemented; the test strategy section lags the committed files).
- **Resolution**: (1) Add a bullet to the test strategy for `tests/probe.rs`:
  "ADR 0018 probe tests (`tests/probe.rs`, 12 tests): positive case on real
  BEAM fixture; negative cases for 9 format families; empty-input edge case."
  (2) Update the real-fixtures bullet to include `otp29_md5_chunks.beam` (OTP
  29, exercises `Recs` and `DbgB` significant chunk parsing and `module_md5`
  over a 4-chunk MD5 significant set).

No other findings. Oracle test (`tests/beam_oracle.rs`, 1 test) iterates all
four oracle entries. Round-trip property test (`tests/decode_realfixture.rs`,
17 tests) covers three BEAMs. Decode unit tests (`tests/decode_unit.rs`,
76 tests) cover per-error-variant IFF reject paths. No `#[ignore]`. Fuzz
target deferred with explicit engineering reason.

### erly-dets

**No findings.** Oracle and fixture discipline are complete:

- `tests/oracle.rs` (1 test): ADR 0008 differential oracle; probe drives
  `dets:foldl/3` over all three committed fixtures; asserts 17 header fields
  + sorted object list match the OTP-extracted TOML digest byte-for-byte.
- `tests/unit.rs` (17 tests): per-error-variant (header truncation, bad
  cookie, bad version, etc.) using hand-corrupted minimal headers.
- `tests/properties.rs` (3 proptest cases): strict parse, permissive parse,
  and cookie-plus-random-tail never panic; 256 cases each. Well-motivated
  (the plausible-header-tail case explicitly exercises the segment-table
  lookup path).
- `tests/probe.rs` (16 tests): ADR 0018 mutual-exclusion cross-format probes.
- No `#[ignore]`. Scope-doc test strategy describes coverage accurately.

### erly-disk-log

**No findings.** Oracle and fixture discipline are complete:

- `tests/oracle.rs` (1 test): ADR 0008 differential oracle; probe drives
  `disk_log:chunk/2` over committed fixtures (halt-log, wrap segments,
  mnesia DCL); asserts entry hex matches `term_to_binary` from OTP.
- `tests/unit.rs` (28 tests): per-error-variant using hand-corrupted
  segments / `.idx` / `.siz` blobs.
- `tests/properties.rs` (4 proptest cases): `parse_segment`,
  `parse_index`, `parse_size`, and header-plus-random-tail never panic;
  256 cases each.
- `tests/probe.rs` (17 tests): ADR 0018 mutual-exclusion cross-format probes.
- No `#[ignore]`. Scope-doc test strategy describes coverage accurately.

### erly-crashdump

**Finding 4: DoD describes `with-distribution.dump` as a real-cluster dump
and claims the oracle probe runs against all three fixtures; both claims
contradict the committed artifacts.**

- **Fixture description mismatch**: The DoD (`docs/crates/erly-crashdump.md`,
  line 665) says "`with-distribution.dump`: a dump from a node that joined a
  cluster, exercising `=visible_node`, `=hidden_node`, `=not_connected`."
  The fixture README (`crates/erly-crashdump/tests/fixtures/README.md`) says
  the fixture is **hand-crafted** because "Regeneration of this fixture
  requires two cooperating OTP nodes to form a cluster before halting, which
  is brittle to automate in a synchronous xtask (EPMD port conflicts, race
  conditions at connect-time)."
- **Oracle overclaim**: The DoD (line 676) says "a probe escript drives
  `crashdump_viewer:start_link/1` against each fixture and emits the
  typed-extracted fields." The committed oracle TOML
  (`crashdump_oracle.toml`) explicitly documents: "NOTE: the
  `with-distribution` entry is hand-curated (not OTP-extracted).
  crashdump_viewer cannot meaningfully read the hand-crafted synthetic
  fixture. Its numeric fields are plausible round numbers that exercise the
  parser, not values extracted from a real OTP node."
- **Impact**: The oracle test (`tests/oracle.rs`) is still meaningful -- it
  asserts our parser produces the expected field values when fed the
  hand-crafted fixture, which pins the distribution-section parser. The
  gap is accuracy of the DoD's description, not missing coverage.
- **Severity**: drift (DoD describes a stronger posture than what ships; the
  actual test coverage is valid but qualitatively different from "OTP-extracted
  oracle entry").
- **Resolution**: Update the DoD to say:
  (1) `with-distribution.dump`: hand-crafted fixture with synthetic
  `=visible_node`, `=hidden_node`, `=not_connected` sections (cluster-dump
  automation is brittle; see `tests/fixtures/README.md` for a manual
  regeneration procedure).
  (2) Oracle: two fixtures (`minimal.dump`, `with-many-processes.dump`) have
  OTP-extracted entries via the `crashdump_viewer` probe;
  `with-distribution.dump` has a hand-curated oracle entry (plausible values
  exercising the parser, not OTP-extracted). The carve-out is documented in
  `crashdump_oracle.toml`.

No other findings. `tests/oracle.rs` uses early-return if the oracle file is
absent (correct: the file is committed, so this path is the regeneration-
workflow fallback, not a test skip). `tests/realfixture.rs` (25 tests) asserts
per-fixture header fields, process counts, and distribution shape.
`tests/proptest_section_index.rs` (7 proptest cases) pins section-index
invariants. `tests/term_roundtrip.rs` (3 tests) and `tests/serde_roundtrip.rs`
(7 tests) cover term decode round-trips. `tests/unit.rs` (51 tests) covers
per-error-variant paths and per-section happy/fail paths. Inline tests in 9
source files (61 total) cover per-parser unit cases. No `#[ignore]`.

### erly-elixir-quoted

**Finding 5: DoD lists two committed fixtures; a third (`short_form_module.ex`)
exists and is exercised by `tests/realfixture.rs`.**

- **DoD** (`docs/crates/erly-elixir-quoted.md`, lines 351-357): "Real-fixture
  tests under `tests/fixtures/`: hand-rolled
  `comprehensive_elixir_quoted.ex`... hand-rolled `simple_elixir_quoted.ex`...
  Both fixtures must compile under the `mise.toml`-pinned toolchain."
- **Code**: `crates/erly-elixir-quoted/tests/fixtures/` contains three files:
  `comprehensive_elixir_quoted.ex`, `simple_elixir_quoted.ex`, and
  `short_form_module.ex`. The file `tests/realfixture.rs` has tests for all
  three: the comprehensive and simple modules are tested in the bulk of the
  file, and `tests/realfixture.rs` contains `short_form_modules_are_captured`
  (validates two modules: `ShortForm.Leaf` and `ShortForm.Rich` with
  `use GenServer`, functions, and alias calls).
- **Severity**: drift (DoD says "Both fixtures" implying exactly two; a third
  fixture and its test were added without updating the DoD).
- **Resolution**: Update the DoD real-fixture bullet to add:
  `hand-rolled `short_form_module.ex`: exercises `defmodule Foo, do: body`
  one-liner (short-form) modules with `use`, function, and alias declarations.
  This fixture exercises the `body_span: None` path for short-form `do:` syntax
  vs the `Some(...)` path for `do ... end` long-form.` Also update "Both
  fixtures" -> "All three fixtures must compile under the `mise.toml`-pinned
  toolchain." Remove the "do: short-form vs do...end long-form -> body_span is
  None vs Some(...)" unit test bullet from the DoD's unit-test list if
  `short_form_module.ex` now covers it via the real-fixture path.

No other findings. `tests/forms.rs` (48 tests), `tests/names.rs` (20 tests),
`tests/positions.rs` (19 tests): per-form, per-name-shape, and per-position
unit tests match the DoD bullet list. No `#[ignore]`. Correct ADR 0008 N/A
posture (source-text scanner, not format/protocol; unit tests + real-fixture
spot checks are the discipline).

### erly-erl-ast

**Finding 6: Test strategy cites `tests/roundtrip.rs`; actual file is
`tests/proptest_round_trip.rs`. Test strategy also omits
`tests/round_trip_realotp.rs` (7 tests) and `tests/printer_unit.rs` (96
tests), though both appear in the DoD section.**

- **Stale filename**: Test strategy (`docs/crates/erly-erl-ast.md`, line 673)
  says "Round-trip property tests. `tests/roundtrip.rs`." No such file exists;
  the actual file is `crates/erly-erl-ast/tests/proptest_round_trip.rs`.
- **Missing test strategy entries**: The test strategy section bullet list
  does not mention `tests/round_trip_realotp.rs` (7 tests: real-OTP
  pretty-printer round-trip, self-skip via `escript_available()`) or
  `tests/printer_unit.rs` (96 tests: per-form-kind printer output). Both are
  documented in the DoD section (lines 558-610), so the DoD is correct; the
  test strategy section did not receive the same updates.
- **Severity**: cosmetic for the stale filename; drift for the missing test
  strategy entries (96-test printer suite and 7-test round-trip-realotp suite
  are material coverage, not trivial omissions).
- **Resolution**: In the Test strategy section: (1) Change
  "`tests/roundtrip.rs`" to "`tests/proptest_round_trip.rs`." (2) Add a
  bullet for `tests/round_trip_realotp.rs`: "Pretty-printer round-trip via OTP
  recompile (`tests/round_trip_realotp.rs`, 7 tests): parse Dbgi -> Module,
  pretty-print, feed through `round_trip_probe.erl`, parse back, compare
  under Anno-equivalence. Self-skips via `escript_available()` when the BEAM
  toolchain is absent." (3) Add a bullet for `tests/printer_unit.rs`: "Printer
  unit tests (`tests/printer_unit.rs`, 96 tests): per-form pretty-printer
  output assertions."

No other findings. `tests/erl_ast_oracle.rs` (1 test): ADR 0008 differential
oracle; probe drives `compile:file/2` over curated sources, asserts decoded AST
matches structural fingerprint. `tests/realfixture.rs` (2 tests): parse `Dbgi`
from `test_simple.beam` and `cross_lang_calls_gleam.beam`. `tests/parse_*_unit.rs`
suites (22 + 36 + 73 + 81 + 27 tests): per-form, per-type, per-expression,
per-complex-form, per-error unit coverage. `tests/proptest_round_trip.rs`
(5 proptest cases): correct proptest discipline with explicit coverage-scope
documentation. `src/equivalence.rs` inline tests (2). No `#[ignore]`; realotp
tests use `escript_available()` self-skip (correct discipline for non-OtpFixture
availability checks in source-scanning crates).

### erly-io-host-core

**No findings.** This crate has no `tests/` directory by design: the DoD
states "tests live in `erly-io-host-blocking` and `erly-io-host-tokio`; the
core has no concrete-node test dependency." The test strategy section confirms
this posture and names the bridge test files (`io_host.rs` and `realotp.rs`
in both runtime crates). The ADR 0036 oracle posture ("Owns") is correctly
described: the bridge `realotp.rs` tests are the effective differential oracle.
No inline tests in source files. No `#[ignore]`.

## Summary

| Severity | Count |
|----------|-------|
| Blocker  | 0     |
| Drift    | 4     |
| Cosmetic | 1     |

**Drift findings:**

1. `erly-supervisor-host-core` -- test discipline section lists 4
   cross_substrate scenarios; the file contains 10 (F-0003 and F-0007 cases
   added after initial documentation).

2. `erly-genserver-core` -- DoD names only `tests/cross_substrate.rs`;
   `tests/callback_dispatch.rs` (11 tests covering GenServer trait dispatch)
   is not mentioned anywhere in the scope doc.

3. `erly-beam-format` -- test strategy section omits `tests/probe.rs` (12 ADR
   0018 probe tests); also omits `otp29_md5_chunks.beam` from the real-fixtures
   bullet (it is present in the oracle and exercised by `beam_oracle.rs`).

4. `erly-crashdump` -- DoD describes `with-distribution.dump` as a real-cluster
   dump and claims the oracle probe runs against all three fixtures; both
   contradict the committed artifacts (fixture is hand-crafted, oracle entry is
   hand-curated). Coverage is valid; description overstates it.

5. `erly-elixir-quoted` -- DoD lists two committed fixtures; a third
   (`short_form_module.ex`) was added and exercised by `tests/realfixture.rs`
   without updating the DoD.

**Cosmetic finding:**

6. `erly-erl-ast` -- test strategy cites `tests/roundtrip.rs`; actual file is
   `tests/proptest_round_trip.rs`. Also omits `tests/round_trip_realotp.rs`
   (7 tests) and `tests/printer_unit.rs` (96 tests) from the test strategy
   section, though both are documented in the DoD section.

## Cross-cutting patterns observed

**Strong positives:**

- `#[ignore]` is absent from all 12 crates. Self-skip discipline is correct
  throughout: `OtpFixture::start` returning `None => return` (used by any
  crate with live OTP tests), `escript_available()` self-skip for
  `erly-erl-ast`'s `round_trip_realotp.rs`, and early-return on absent oracle
  file for `erly-crashdump` (a committed-oracle fallback, not a test skip).
- Format crates (`erly-beam-format`, `erly-dets`, `erly-disk-log`,
  `erly-crashdump`) all have committed ADR 0008 differential oracle files
  with probe-generated fixture digests. Oracle discipline is uniformly in
  place for this category. `erly-crashdump`'s `with-distribution.dump` oracle
  gap is documented honestly (hand-curated, with a README explaining why the
  automated path is brittle) -- the transparency is correct, the scope doc's
  claim is what needs fixing.
- Format crates all have proptest panic-freedom ("never panics on arbitrary
  bytes") suites. `erly-dets` has the richest property test in the batch:
  three proptest cases including a plausible-header-plus-random-tail path that
  exercises segment-table lookups rather than tripping the header guard
  immediately.
- Host-core crates uniformly use `StubSubstrate` from
  `erly-node-substrate-conformance` rather than concrete-node dependencies in
  their tests -- the ADR 0034 seam is correctly exploited throughout.
- `erly-pg-host-core`'s oracle is the strongest in the batch: pins both
  overlay cardinality (OTP-B `get_members` agreement) AND exact pid set
  self-consistency in the same committed fixture. Two assertions for the price
  of one fixture.

**Scope-doc maintenance gap (pattern continues from batches 2-4):**

- All five findings are scope-doc text lagging implementation. The pattern
  in this batch: test files added (F-0003/F-0007 scenarios in supervisor-host-
  core, callback_dispatch.rs in genserver-core, short_form_module.ex in
  elixir-quoted, probe.rs + otp29 fixture in beam-format) without updating
  scope-doc test descriptions; and scope doc claims about artifacts that were
  corrected in the artifacts themselves (crashdump fixture README + oracle TOML
  comment) without propagating back to the scope doc.
- The `erly-erl-ast` cosmetic (stale filename `roundtrip.rs`) is the same
  class seen in batch 2 (`erly-erldist` citing `tests/erldist_unit.rs`) --
  a rename that updated the file but not the test strategy reference.

**No fabricated stubs, no missing oracle obligations, no blocking gaps.**
