# Test-discipline sweep -- axis-3 batch 11, 2026-06

Twelve-crate slice: the anchor tokio client, the appup format crate,
the behaviours analysis crate, the code-host-{blocking,core,tokio}
triplet, the elixir-{dbgi,spec} format crates, the file BIF codec,
the file-blocking client, and the global-host-{blocking,tokio} bridge
pair. Continues from batches 1-10.

## Slice

erly-anchor-tokio, erly-appup, erly-behaviours,
erly-code-host-blocking, erly-code-host-core, erly-code-host-tokio,
erly-elixir-dbgi, erly-elixir-spec,
erly-file, erly-file-blocking,
erly-global-host-blocking, erly-global-host-tokio.

## Methodology

Same as batches 1-10:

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

### erly-anchor-tokio

**Finding 1: No `## Test strategy` section; DoD mentions test files
by name but gives no counts; 12 inline tests in `src/error.rs` absent
from scope doc.**

- **Sections present** (`docs/crates/erly-anchor-tokio.md`): `## What
  this crate is`, `## Oracle posture`, `## Out of scope`, `## Definition
  of done for v0.1`. No `## Test strategy` section.
- **DoD** (lines 171-179): names `tests/lifecycle.rs`,
  `tests/reply_unwrapping.rs`, and `tests/realotp.rs` with scenario
  descriptions but no counts.
- **Actual test counts**:
  - `tests/lifecycle.rs` (13 `#[tokio::test]` functions): drive-loop
    sequential calls, drop-no-envelope, error-variant paths, orphan
    semantics.
  - `tests/reply_unwrapping.rs` (12 `#[tokio::test]` functions):
    per-BIF happy paths via `MockAsyncAdapter`.
  - `tests/realotp.rs` (3 `#[tokio::test(flavor = "multi_thread")]`
    functions): disconnect fires cleanup, explicit cleanup_now,
    dismiss keeps state.
  - `src/error.rs` (12 `#[test]` functions): per-variant `Display`
    and `From` impl coverage for `AnchorTokioClientError`.
- **Self-skip**: `tests/realotp.rs` uses `OtpFixture::start` returning
  `None`. Correct discipline.
- **Severity**: drift (no `## Test strategy` section; no counts for any
  test file; 12 inline error tests absent).
- **Resolution**: Add a `## Test strategy` section naming all four test
  locations with counts: `tests/lifecycle.rs` (13), `tests/
  reply_unwrapping.rs` (12), `tests/realotp.rs` (3), `src/error.rs`
  (12).

No `#[ignore]`. ADR 0016 oracle carve-out correctly stated. No
fabricated stubs.

### erly-appup

**Finding 2: Test strategy section describes test categories without
naming specific test files or counts; 6 test files totalling ~90 tests
are unaddressed.**

- **Test strategy** (`docs/crates/erly-appup.md`, lines 405-444):
  four bullets describing "unit tests", "real-fixture round-trip",
  "property tests", and "oracle posture". No file names, no counts.
- **Actual test files**:
  - `tests/unit_term_shapes.rs` (45 tests): per-instruction-tag
    hand-constructed term shapes; the dominant unit test file.
  - `tests/unit_errors.rs` (26 tests): per-`AppupError`-variant
    negative paths.
  - `tests/unit_printer_regressions.rs` (2 tests): regression coverage
    for printer edge cases (`Map`-arg placeholder, BigInt shift
    overflow).
  - `tests/source_bytes.rs` (7 tests): `from_source_bytes` end-to-end
    validation, composing `from_term` + `erly-erl-term`.
  - `tests/realfixture.rs` (2 tests): fixture round-trip and
    instruction-coverage assertions against committed `.appup`
    fixtures.
  - `tests/proptest_round_trip.rs` (2 proptest blocks): round-trip
    property tests for `Instruction`.
- **Severity**: drift (no file names, no counts, and `tests/
  source_bytes.rs` + `tests/unit_printer_regressions.rs` have no
  description matching any strategy bullet).
- **Resolution**: Replace the category-level bullets with file-level
  entries naming each of the six test files with counts.

No `#[ignore]`. ADR 0010 oracle inherit posture correctly stated and
well-reasoned. No fabricated stubs.

### erly-behaviours

**Finding 3: Test strategy names all four external test files but
gives no counts; 3 inline tests in `src/surface.rs` are absent.**

- **Test strategy** (`docs/crates/erly-behaviours.md`, lines 348-386):
  three bullets naming `tests/discovery.rs`, `tests/
  surface_extraction.rs`, `tests/validation.rs` (combined), and
  `tests/realfixture.rs`. No counts given for any file.
- **Actual test counts**:
  - `tests/discovery.rs` (7 tests).
  - `tests/realfixture.rs` (9 tests).
  - `tests/surface_extraction.rs` (13 tests).
  - `tests/validation.rs` (7 tests).
- **Inline tests not mentioned**:
  - `src/surface.rs` (3 tests): inline unit tests for the
    `BehaviourSurface` extraction utilities.
- **Severity**: drift (3 inline tests absent; no counts for any file).
- **Resolution**: Add counts to each external test file bullet. Add a
  bullet: "Inline surface tests (`src/surface.rs`, 3 tests):
  `BehaviourSurface` extraction utility coverage."

No `#[ignore]`. ADR 0010 oracle inherit posture correctly stated.
No fabricated stubs.

### erly-code-host-blocking

**No findings.** `## Test coverage` section names all 11 tests
individually with accurate function names. Actual `#[test]` count
(11) matches the DoD claim (11). No inline tests in `src/`.

ADR 0016 oracle carve-out correctly inherited from `erly-code-host-
core` per ADR 0036. No `#[ignore]`. No fabricated stubs.

Note (cosmetic): the section is named `## Test coverage` rather than
the `## Test strategy` convention used in the rest of the fleet. No
accuracy gap; the content is more complete than the typical strategy
section. Resolution is cosmetic rename if uniformity is desired.

### erly-code-host-core

**Finding 4: DoD claims 13 tests in `tests/dispatch.rs` but the file
contains 14; 2 inline tests in `src/host.rs` are absent from the
`## Test discipline` section.**

- **DoD** (line 143): "Unit tests via `StubSubstrate` in
  `tests/dispatch.rs`: 13 tests covering all dispatch shapes."
- **Actual count**: 14 `#[test]` functions in `tests/dispatch.rs`.
  The 14th test is `with_substrate_spawns_with_trap_exit_true`, added
  after the DoD was written.
- **`## Test discipline` section** (lines 165-176): names
  `tests/dispatch.rs` and the bridge integration tests but gives no
  counts and does not mention inline tests.
- **Inline tests not mentioned**:
  - `src/host.rs` (2 tests): `path_to_charlist_non_utf8_bytes` (Unix-
    only, guarded with `#[cfg(unix)]`) and
    `path_to_charlist_multibyte_utf8_yields_bytes_not_codepoints`.
    These are the only tests for the charlist path encoder, a function
    whose correctness is OTP-protocol-significant.
- **Severity**: drift (DoD count mismatch by one; the two charlist-
  encoder inline tests are the only coverage for a protocol-significant
  path and are not visible from the scope doc).
- **Resolution**: (1) Update DoD count from 13 to 14. (2) Add a bullet
  to `## Test discipline`: "Inline charlist encoder tests
  (`src/host.rs`, 2 tests, including `#[cfg(unix)]` non-UTF-8 path
  preservation)."

Note (cosmetic): the section is named `## Test discipline` rather than
`## Test strategy`. Same concern as `erly-code-host-blocking`.

No `#[ignore]`. ADR 0036 oracle deferral correctly stated with trigger.
No fabricated stubs.

### erly-code-host-tokio

**No findings.** `## Test coverage` section lists all 11 async tests
by function name. Actual `#[tokio::test]` count (11) matches DoD
claim. No inline tests in `src/`.

ADR 0036 oracle posture inherited from core. No `#[ignore]`. No
fabricated stubs.

Note (cosmetic): same `## Test coverage` naming note as the blocking
sibling.

### erly-elixir-dbgi

**Finding 5: No `## Test strategy` section; DoD mentions test
existence but does not name test files or give counts.**

- **Sections present** (`docs/crates/erly-elixir-dbgi.md`): `## What
  this crate is`, `## Scope`, `## Out of scope`, `## Definition of
  done for v0.1`, `## Trust model`, `## Performance budget`, `##
  Runtime stance`, `## Open questions`, `## Notes on design choices`.
  No `## Test strategy` section.
- **DoD** (lines 310-326): refers to "unit tests", "real-fixture
  tests", and "differential oracle" in prose without naming specific
  test files or counts.
- **Actual test files**:
  - `tests/elixir_dbgi_oracle.rs` (1 test): ADR 0008 differential
    oracle against `tests/fixtures/elixir_dbgi_oracle.toml`.
  - `tests/fixture_beam.rs` (11 tests): per-fixture `.beam` parsing
    assertions against committed Elixir-compiled fixtures.
  - `tests/unit.rs` (36 tests): per-shape decode and per-error-variant
    negative paths.
- **Severity**: drift (no `## Test strategy` section; 3 test files
  totalling 48 tests unnamed and uncounted).
- **Resolution**: Add a `## Test strategy` section naming all three
  test files with counts: `tests/unit.rs` (36), `tests/fixture_beam.rs`
  (11), `tests/elixir_dbgi_oracle.rs` (1, ADR 0008 oracle).

Oracle discipline correct (ADR 0008 present). No `#[ignore]`. No
fabricated stubs.

### erly-elixir-spec

**Finding 6: Test strategy section describes categories without naming
test files or counts; 23 inline tests in `src/adapter.rs` are absent.**

- **Test strategy** (`docs/crates/erly-elixir-spec.md`, lines
  187-194): two bullets ("Unit tests: per the DoD list, on
  constructed/real Term bodies." and "Real fixtures + cross-language
  differential oracle"). No file names, no counts.
- **Actual test files and counts**:
  - `tests/cross_language_oracle.rs` (6 tests): ADR 0008 cross-
    language differential oracle asserting structural equality of
    Elixir and Erlang spec/type/callback parses.
  - `src/adapter.rs` (23 inline tests): per-kind unit tests
    (`parse_spec_simple`, `parse_type_public`, `parse_type_private`,
    `parse_type_opaque`, `parse_type_with_param`, bounded-fun, remote
    type, user type, callback, macrocallback, error paths) against
    hand-constructed `ElixirDbgi` values.
- **Severity**: drift (23 inline tests absent and unnamed; no counts
  for either test location).
- **Resolution**: Add file-level bullets to the test strategy naming
  `tests/cross_language_oracle.rs` (6 tests, ADR 0008 oracle) and
  `src/adapter.rs` (23 inline unit tests) with counts.

Oracle discipline correct (ADR 0008 present via cross-language oracle).
No `#[ignore]`. No fabricated stubs.

### erly-file

**Finding 7: Test strategy names both external test files but gives no
counts; 8 inline tests in `src/error.rs` are absent.**

- **Test strategy** (`docs/crates/erly-file.md`, lines 362-384): names
  `tests/encoding.rs` and `tests/decoding.rs` with content
  descriptions but no counts. No mention of `src/error.rs`.
- **Actual test counts**:
  - `tests/encoding.rs` (18 tests): per-encoder shape assertions for
    all three encoders.
  - `tests/decoding.rs` (57 tests): happy-path and typed-error paths
    for all three parse functions; `max_bytes` cap cases, posix-atom
    sweep, `FileType::Unknown` forward-compat, `Access` error paths.
  - `src/error.rs` (8 tests): per-`FileError` variant `Display` and
    `From` impl coverage.
- **Severity**: drift (8 inline tests absent; no counts for either
  named test file).
- **Resolution**: Add counts to `tests/encoding.rs` (18) and
  `tests/decoding.rs` (57) bullets. Add a bullet: "Inline error tests
  (`src/error.rs`, 8 tests): per-variant `Display` / `From` coverage."

Oracle deferred with explicit engineering reason (integration test in
`erly-file-blocking` covers the round trip in the interim). No
`#[ignore]`. No fabricated stubs.

### erly-file-blocking

**Finding 8: Test strategy names all three external test files with
content descriptions but gives no counts; 6 inline tests in
`src/error.rs` are absent.**

- **Test strategy** (`docs/crates/erly-file-blocking.md`, lines
  202-218): three bullets naming `tests/lifecycle.rs`,
  `tests/reply_unwrapping.rs`, and `tests/realotp.rs` with content
  descriptions but no counts. No mention of `src/error.rs`.
- **Actual test counts**:
  - `tests/lifecycle.rs` (9 tests): sequential-call ordering, drop-no-
    envelope, codec-error-then-recovery, send-failure, NodeDown,
    default-cap enforcement, exact-fit-cap, list_dir entry decoding,
    read_file_info path.
  - `tests/reply_unwrapping.rs` (19 tests): happy paths for
    `read_file`, `read_file_with_max`, `list_dir`, `read_file_info`,
    `read_file_info_with_opts`; enoent routing; `FileTooLarge`;
    malformed reply; adapter send failure; `NodeDown` display.
  - `tests/realotp.rs` (1 test): self-skipping integration test
    against a real OTP node.
  - `src/error.rs` (6 tests): per-`FileClientError` variant `Display`
    and `From` impl coverage.
- **Self-skip**: `tests/realotp.rs` uses `OtpFixture::start` returning
  `None`. Correct discipline.
- **Severity**: drift (6 inline tests absent; no counts for any file).
- **Resolution**: Add counts to each test file bullet. Add a bullet:
  "Inline error tests (`src/error.rs`, 6 tests): per-variant `Display`
  / `From` coverage."

No `#[ignore]`. ADR 0016 oracle carve-out correctly stated. No
fabricated stubs.

### erly-global-host-blocking

**No findings.** `## Test strategy` section names `tests/registry.rs`
and describes coverage content (liveness gating, dead-pid overwrite,
remote routing, multi-name opt-in, non-atom term names). DoD bullet
gives the count as 22, which matches the actual `#[test]` count (22).
The strategy section itself does not repeat the count, but the DoD
provides it -- sufficient.

No `#[ignore]`. No live OTP dependency (real `Node`, no `OtpFixture`).
Oracle N/A posture correctly reasoned. No fabricated stubs.

### erly-global-host-tokio

**Finding 9: Test strategy and DoD claim full parity with the blocking
sibling; actual coverage is missing 4 blocking scenarios.**

- **Test strategy** (`docs/crates/erly-global-host-tokio.md`, lines
  81-97): "mirrors the blocking sibling's coverage over a real
  `erly-node-tokio` `Node` (subscribed mailboxes for liveness, dead-
  pid overwrite, remote-pid routing, multi-name opt-in, non-atom term
  names, `send` semantics)."
- **DoD** (lines 117-125): "Full parity surface vs blocking sibling:
  liveness gating, dead-pid overwrite, remote routing, multi-name
  opt-in, non-atom term names, `PidAlreadyRegistered`, idempotent
  unregister, `NotRegistered` on dead pid send -- all present."
- **Actual tokio test count**: 17 (16 `#[tokio::test]` + 1 `#[test]`).
  **Blocking sibling test count**: 22.
- **Blocking scenarios absent from tokio**:
  - `register_two_different_pids_under_different_names_succeeds`
  - `whereis_name_returns_pid_after_subscribe`
  - `send_distinguishes_same_name_different_creation_as_remote`
  - `distinct_term_names_do_not_collide`
  - `multi_name_rejected_by_default` (default-constructor opt-out path)
- **Severity**: drift (parity claim in both test strategy and DoD is
  factually overstated; five blocking scenarios are absent; the claim
  "Full parity surface vs blocking sibling" and "mirrors the blocking
  sibling's coverage" are inaccurate).
- **Resolution**: (1) Remove or qualify the parity claim: replace
  "mirrors the blocking sibling's coverage" with an accurate statement
  listing the 5 absent scenarios as deferred or as genuine gaps.
  (2) Either add the 5 missing tests or classify them as out-of-scope
  with reasoning.

No `#[ignore]`. No `OtpFixture` (uses real `erly-node-tokio::Node`).
Oracle N/A posture correctly stated. No fabricated stubs.

## Cross-crate patterns

### Inline tests in `src/error.rs` absent from test strategy
(pattern continues)

Findings 1, 7, 8 repeat the dominant pattern from batches 2-10:
inline tests in `src/*.rs` files are absent from the scope-doc test
strategy. This batch: erly-anchor-tokio (12 in `src/error.rs`),
erly-file (8 in `src/error.rs`), erly-file-blocking (6 in
`src/error.rs`). The root cause is the same template gap identified
in prior batches.

### Missing `## Test strategy` sections in format crates

Findings 5 (erly-elixir-dbgi) and Finding 1 (erly-anchor-tokio) show
two crates where test documentation lives only in the DoD bullet list
rather than a dedicated section. A future `erly-elixir-spec` equivalent
of the format-buildout template should include the `## Test strategy`
section. Prior batches found the same gap in `erly-file-host-{blocking,
tokio}`.

### No test file names or counts in strategy (appup, elixir-spec)

Findings 2 and 6 show a variant of the count-omission gap: the test
strategy section exists but describes categories ("unit tests", "real-
fixture round-trip") without naming the actual test files or their
counts. Six test files in appup and two in elixir-spec are effectively
invisible from the strategy. Same underlying root cause as the count-
omission pattern in prior batches.

### DoD count mismatch after post-buildout additions (Finding 4,
erly-code-host-core)

`tests/dispatch.rs` has 14 tests but the DoD says 13. The extra test
(`with_substrate_spawns_with_trap_exit_true`) was added after the DoD
was written without updating the count. The charlist encoder inline
tests (`src/host.rs`) cover a protocol-significant path not visible
from the strategy. Both are scope-doc lag, not fabricated coverage.

### Overstated parity claim (Finding 9, erly-global-host-tokio)

The parity claim ("mirrors the blocking sibling's coverage", "Full
parity surface") is a stronger statement than count-omission; it
asserts equivalence that the code does not fulfill. Five blocking
scenarios are absent. This is the most actionable finding in the batch:
either the tests should be added or the claim should be corrected.

## Summary

| Severity | Count |
|----------|-------|
| Blocker  | 0     |
| Drift    | 9     |
| Cosmetic | 2     |

**Drift findings:**

1. `erly-anchor-tokio` -- no `## Test strategy` section; DoD names
   test files but gives no counts; 12 inline tests in `src/error.rs`
   absent.

2. `erly-appup` -- test strategy describes categories without naming
   6 test files or giving counts; `source_bytes.rs` and
   `unit_printer_regressions.rs` have no matching strategy bullet.

3. `erly-behaviours` -- test strategy names 4 files but no counts;
   3 inline tests in `src/surface.rs` absent.

4. `erly-code-host-core` -- DoD count mismatch (claims 13, actual 14);
   2 inline charlist-encoder tests in `src/host.rs` absent.

5. `erly-elixir-dbgi` -- no `## Test strategy` section; 3 test files
   totalling 48 tests unnamed and uncounted.

6. `erly-elixir-spec` -- test strategy describes categories without
   naming files or counts; 23 inline tests in `src/adapter.rs` absent.

7. `erly-file` -- test strategy names 2 files but no counts; 8 inline
   tests in `src/error.rs` absent.

8. `erly-file-blocking` -- test strategy names 3 files but no counts;
   6 inline tests in `src/error.rs` absent.

9. `erly-global-host-tokio` -- parity claim overstated; 5 blocking
   scenarios absent from tokio coverage; DoD and strategy both assert
   "full parity" that the code does not fulfill.

**Cosmetic findings:**

- `erly-code-host-blocking` -- section named `## Test coverage` rather
  than `## Test strategy`; content is accurate and more complete than
  typical.

- `erly-code-host-tokio` -- same naming convention divergence.

**Clean crates (no findings):**

- `erly-code-host-blocking` -- 11 tests named accurately; count
  correct.
- `erly-code-host-tokio` -- 11 async tests named accurately; count
  correct.
- `erly-global-host-blocking` -- 22 tests; count in DoD correct;
  content description accurate.

## Cross-cutting observations

**Strong positives:**

- No `#[ignore]` attributes in any of the 12 crates. Self-skip
  discipline is correct throughout.
- Oracle discipline is correct in all format crates: ADR 0008
  oracle present for `erly-elixir-dbgi` (oracle.toml) and
  `erly-elixir-spec` (cross-language oracle); ADR 0010 carve-out
  correctly applied for `erly-appup` and `erly-behaviours`; ADR 0008
  deferral with trigger correctly stated for `erly-file`; ADR 0016
  carve-out correctly applied for blocking clients.
- No fabricated stubs in any crate.
- Self-skip discipline correct in `erly-anchor-tokio/tests/realotp.rs`
  and `erly-file-blocking/tests/realotp.rs`: both use
  `OtpFixture::start` returning `None`.

**Scope-doc maintenance gap (pattern continues from batches 2-10):**

Nine of nine drift findings are scope-doc text lagging implementation.
The dominant sub-patterns:
- Inline `src/error.rs` tests absent from test strategy: three crates
  this batch (anchor-tokio, file, file-blocking). Same root cause as
  batches 2-10.
- Missing `## Test strategy` section: two crates (elixir-dbgi,
  anchor-tokio). Prior batches saw this in file-host-{blocking,tokio}.
- No file names or counts in existing strategy section: two crates
  (appup, elixir-spec). A category description without filenames is
  only marginally better than no section.
- Overstated parity claim (Finding 9): this is the most actionable
  finding. "Full parity" language is stronger than count-omission
  and misleads a reviewer doing cross-substrate confirmation.
