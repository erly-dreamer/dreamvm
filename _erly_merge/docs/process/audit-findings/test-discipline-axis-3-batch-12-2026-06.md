# Test-discipline sweep -- axis-3 batch 12, 2026-06

SATURATION: this batch covers the final 14 crates; all 149 workspace crates
have now been audited under axis 3. See saturation note at the end.

## Slice

erly-global-tokio, erly-io-lib, erly-pg-host-blocking, erly-pg-host-tokio,
erly-pg-tokio, erly-port-info, erly-project, erly-project-lock,
erly-project-probe, erly-release, erly-relup, erly-system-info,
erly-tracer-client, erly-ttb.

## Methodology

Same as batches 1-11:

1. Listed all test files (`find crates/<name>/tests -name "*.rs"`) and
   source files containing `#[cfg(test)]` blocks.
2. Scanned for `#[ignore]` attributes.
3. Checked self-skip discipline: live/realotp tests probe for tool or
   node availability and return early without failing.
4. Verified round-trip property tests exist for encode/decode pairs.
5. Verified oracle coverage (ADR 0008) for format/protocol crates.
6. Checked for fabricated stub returns.
7. Verified scope-doc DoD and test-strategy claims match what ships in
   the test files, including file names and test counts.
8. Spot-checked lifecycle and wire-encoding tests for coverage gaps.

## Findings

### erly-global-tokio

**Finding 1: Test strategy and DoD both mention `src/error.rs` inline
tests but give no count; 8 inline tests are present.**

- **DoD** (line 160): "[x] `src/error.rs` inline tests -- `From` impl
  round-trips ... display assertions, and `Connect` error propagation."
  No count.
- **Test strategy** (line 205): "`src/error.rs` inline tests. Unit-
  level coverage of `From` impl round-trips ... display assertions, and
  `Connect` error propagation." No count.
- **Actual inline test count**: 8 `#[test]` functions in `src/error.rs`.
- **External test count**: 12 `#[tokio::test]` functions in
  `tests/reply_unwrapping.rs`. Neither DoD nor strategy gives a count
  for this file.
- **Severity**: drift (no counts given anywhere; both DoD and test
  strategy describe inline tests by content but omit the count).
- **Resolution**: Add counts to both DoD and test strategy:
  `tests/reply_unwrapping.rs` (12 async tests), `src/error.rs` (8
  inline tests).

No `#[ignore]`. ADR 0016 oracle carve-out correctly stated. No
fabricated stubs.

### erly-io-lib

**Finding 2: No `## Test strategy` section; DoD mentions tests only by
category without naming test files or giving counts.**

- **Sections present** (`docs/crates/erly-io-lib.md`): `## What this
  crate is`, `## Scope`, `## Performance budget`, `## Out of scope`,
  `## Definition of done`. No `## Test strategy` section.
- **DoD** (lines 117-120): "[x] Differential oracle against OTP
  `io_lib:format/2` + `io_lib:write/1` (ADR 0008), self-skipping without
  a toolchain." and "[x] Unit tests for the API surface and error paths."
  No file names, no counts.
- **Actual test files**:
  - `tests/api.rs` (10 tests): per-control-sequence and per-API-entry
    happy-path tests for `format`, `write`, and `write_limited`.
  - `tests/oracle.rs` (1 test): ADR 0008 differential oracle against
    `tests/fixtures/io_lib_oracle.toml`, runs by default (toolchain-free
    at run time; fixture committed).
- **Oracle self-skip**: `tests/oracle.rs` runs by default from committed
  fixtures; no toolchain needed, no self-skip probe. Correct discipline.
- **Severity**: drift (no `## Test strategy` section; 2 test files
  totalling 11 tests unnamed and uncounted; oracle correctness is
  accurate but file name absent).
- **Resolution**: Add a `## Test strategy` section naming both test
  files with counts: `tests/api.rs` (10 tests), `tests/oracle.rs` (1
  test, ADR 0008 differential oracle).

No `#[ignore]`. No inline tests in `src/`. No fabricated stubs.

### erly-pg-host-blocking

**No findings.** `## Test coverage` section names all 3 integration
tests by function name. Actual `#[test]` count (3) matches. ADR 0036
oracle carve-out correctly stated. No `#[ignore]`. No fabricated stubs.

Note (cosmetic): section named `## Test coverage` rather than
`## Test strategy`; same naming divergence as `erly-code-host-blocking`
(batch 11). Content is accurate and more detailed than typical.

### erly-pg-host-tokio

**No findings.** `## Test coverage` section names all 5 async
integration tests by function name. Actual `#[tokio::test]` count (5)
matches. ADR 0036 oracle carve-out correctly stated. No `#[ignore]`.
No fabricated stubs.

Note (cosmetic): same `## Test coverage` naming divergence as the
blocking sibling.

### erly-pg-tokio

**No findings.** DoD lists `tests/reply_unwrapping.rs` (12 async tests)
and `src/error.rs` inline tests (8) -- both with accurate counts. Test
strategy names both locations with counts and describes coverage content
in detail. Actual counts match (12 and 8 respectively). ADR 0016
carve-out correctly stated. No `#[ignore]`. No fabricated stubs.

### erly-port-info

**Finding 3: Test strategy names both external test files but gives no
counts; 5 inline tests in `src/error.rs` are absent.**

- **Test strategy** (`docs/crates/erly-port-info.md`, lines 247-263):
  names `tests/encoding.rs` and `tests/decoding.rs` with content
  descriptions (per-encoder shapes, per-parse-function happy and error
  paths). No counts.
- **Actual test counts**:
  - `tests/encoding.rs` (12 tests): per-encoder shape assertions for all
    three encoders; per-Item variant wire atom coverage.
  - `tests/decoding.rs` (50 tests): happy paths and typed-error paths
    for all three parse functions: `ports/0`, `port_info/1`,
    `port_info/2` with all 14 `Item` variants.
  - `src/error.rs` (5 tests): per-`PortInfoError` variant `Display` and
    `From` coverage.
- **Severity**: drift (5 inline tests absent; no counts for either
  named external test file).
- **Resolution**: Add counts to `tests/encoding.rs` (12) and
  `tests/decoding.rs` (50) bullets. Add a bullet: "Inline error tests
  (`src/error.rs`, 5 tests): per-variant `Display` / `From` coverage."

Oracle deferred with explicit engineering reason (integration test in
`erly-port-info-blocking` covers the gap in the interim). No
`#[ignore]`. No fabricated stubs.

### erly-project

**Finding 4: Test strategy describes categories without naming test
files or counts; 45 inline tests across three source files are absent.**

- **Test strategy** (`docs/crates/erly-project.md`, lines 329-345):
  three bullets -- "Unit tests", "Real fixtures", "No oracle" / "No fuzz
  target". No file names, no counts.
- **Actual test locations**:
  - `tests/detect.rs` (13 tests): per-fixture detection assertions
    against the 5 committed project trees, plus negative cases.
  - `tests/unit.rs` (19 tests): per-component unit tests.
  - `src/gleam.rs` (9 tests): inline unit tests for Gleam detector path
    parsing, version extraction, and fallback behaviour.
  - `src/rebar3.rs` (13 tests): inline unit tests for rebar3 multi-app
    detection, app-name resolution from `.app.src`, `apps_dirs` /
    `libs_dirs` paths.
  - `src/mix.rs` (23 tests): inline unit tests for Mix umbrella
    detection, `apps_path:` / `apps/` heuristics, app-name extraction.
- **Total unmentioned inline tests**: 45 (9 + 13 + 23).
- **Severity**: drift (no file names or counts anywhere in the test
  strategy; 45 inline tests covering the detector implementations are
  invisible from the scope doc).
- **Resolution**: Replace the category-level bullets with file-level
  entries: `tests/detect.rs` (13), `tests/unit.rs` (19), and inline
  sections: `src/gleam.rs` (9), `src/rebar3.rs` (13), `src/mix.rs` (23).

No `#[ignore]`. No fabricated stubs.

### erly-project-lock

**Finding 5: Test strategy names both unit-test files but gives no
counts; `tests/realfixture.rs` is named but also uncounted.**

- **Test strategy** (`docs/crates/erly-project-lock.md`, lines
  309-318): names `tests/rebar_lock.rs`, `tests/mix_lock.rs`, and
  `tests/realfixture.rs` (the latter implicitly in the "Real fixtures"
  bullet). No counts for any file.
- **Actual test counts**:
  - `tests/rebar_lock.rs` (15 tests): per-shape decode tests with
    hand-constructed rebar.lock content.
  - `tests/mix_lock.rs` (17 tests): per-shape decode tests with
    hand-constructed mix.lock content.
  - `tests/realfixture.rs` (5 tests): four committed lock files parsed
    and spot-checked per the DoD.
- **Severity**: drift (no counts for any of the three test files).
- **Resolution**: Add counts: `tests/rebar_lock.rs` (15),
  `tests/mix_lock.rs` (17), `tests/realfixture.rs` (5).

No `#[ignore]`. No inline tests in `src/`. ADR 0010 oracle posture
correctly stated. No fabricated stubs.

### erly-project-probe

**Finding 6: Test strategy names `tests/unit.rs`, `tests/parse.rs`
implicitly, and `tests/live.rs` but gives no counts; 12 inline tests
across two source files are absent.**

- **Test strategy** (`docs/crates/erly-project-probe.md`, lines
  344-375): four bullets naming `tests/unit.rs` (45 tests by
  description), the differential oracle in `tests/parse.rs` (implied;
  not named explicitly), `tests/live.rs` (named in the "Live smoke test"
  bullet). No counts for any file.
- **Actual test counts**:
  - `tests/unit.rs` (45 tests): per-parser happy-path and per-error-
    variant tests.
  - `tests/parse.rs` (4 tests): oracle-backed parse assertions (loads
    committed oracle output; runs pure parsers; asserts structure).
  - `tests/live.rs` (4 tests): live subprocess smoke tests with self-
    skip via `tool_available(name)`.
  - `src/latin1_escape.rs` (9 tests): inline unit tests for the Latin-1
    escape sequence decoder (the rebar3 stdout normaliser).
  - `src/rebar3.rs` (3 tests): inline unit tests for ANSI strip
    helpers.
- **Self-skip**: `tests/live.rs` uses `tool_available` returning early
  without panic when the binary is missing. Correct discipline, and
  notably the scope doc explicitly describes this pattern.
- **Severity**: drift (no counts for any named or implied test file;
  12 inline tests across `src/latin1_escape.rs` and `src/rebar3.rs`
  absent from the strategy; `tests/parse.rs` is named only by implication
  in the "Differential oracle" bullet without a file name or count).
- **Resolution**: Add explicit file names and counts to all four bullets:
  `tests/unit.rs` (45), `tests/parse.rs` (4, ADR 0008 oracle tests),
  `tests/live.rs` (4, self-skip live smoke tests), inline:
  `src/latin1_escape.rs` (9), `src/rebar3.rs` (3).

No `#[ignore]`. ADR 0008 oracle present and correctly stated. No
fabricated stubs.

### erly-release

**Finding 7: Test strategy describes categories without naming test
files or counts; 5 inline tests in `src/walk.rs` are absent.**

- **Test strategy** (`docs/crates/erly-release.md`, lines 433-454):
  three bullets -- "Unit tests", "Real-fixture walk tests", "Property
  tests". No file names, no counts.
- **Actual test locations**:
  - `tests/unit_rel_term.rs` (17 tests): per-`RelApplication`-arity
    hand-constructed term shapes.
  - `tests/unit_walk_errors.rs` (18 tests): per-`ReleaseError`-variant
    paths from hand-constructed malformed tarballs.
  - `tests/unit_path_traversal.rs` (7 tests): path traversal rejection
    tests (`../`, absolute paths).
  - `tests/rel_source_bytes.rs` (4 tests): `from_rel_source_bytes`
    composed-entry tests.
  - `tests/realfixture.rs` (4 tests): decode committed tarballs; assert
    structural digests.
  - `tests/proptest_rel_round_trip.rs` (5 tests): `from_rel_term` /
    `rel_to_term` round-trip property tests.
  - `src/walk.rs` (5 tests): inline unit tests for path-role
    classification, the canonical tarball walk helper.
- **Severity**: drift (no file names or counts in strategy; 5 inline
  `src/walk.rs` tests cover path-role classification, a correctness-
  significant function, and are invisible from the scope doc; 6 external
  test files uncounted).
- **Resolution**: Replace category bullets with file-level entries for
  all six external test files with counts. Add an inline bullet:
  "`src/walk.rs` (5 tests): path-role classification coverage."

No `#[ignore]`. No fabricated stubs.

### erly-relup

**Finding 8: Test strategy describes categories without naming test
files or counts.**

- **Test strategy** (`docs/crates/erly-relup.md`, lines 327-351):
  four bullets -- "Unit tests", "Real-fixture round-trip", "Property
  tests", "Oracle posture (ADR 0008 + ADR 0010 inherit)". No file names,
  no counts.
- **Actual test files and counts**:
  - `tests/unit_term_shapes.rs` (22 tests): per-low-level-instruction-
    tag term shapes; one test per tag.
  - `tests/unit_errors.rs` (40 tests): per-`RelupError`-variant negative
    paths.
  - `tests/realfixture.rs` (2 tests): decode committed fixtures; assert
    round-trip via from_term / re-parse.
  - `tests/source_bytes.rs` (4 tests): `from_source_bytes` composed-
    entry tests.
  - `tests/proptest_round_trip.rs` (5 proptest blocks): `from_term` /
    `to_term` round-trip property tests for `LowLevelInstruction`.
- **Severity**: drift (no file names or counts for any of the five test
  files in the strategy; the 40-test `unit_errors.rs` and 22-test
  `unit_term_shapes.rs` are the dominant coverage but are unnamed).
- **Resolution**: Replace category bullets with file-level entries:
  `tests/unit_term_shapes.rs` (22), `tests/unit_errors.rs` (40),
  `tests/realfixture.rs` (2), `tests/source_bytes.rs` (4),
  `tests/proptest_round_trip.rs` (5 proptest blocks).

No `#[ignore]`. No inline tests in `src/`. ADR 0010 oracle inherit
posture correctly reasoned. No fabricated stubs.

### erly-system-info

**Finding 9: Test strategy names four external test files with one
count (proptest: 7); 4 inline tests in `src/error.rs` are absent.**

- **Test strategy** (`docs/crates/erly-system-info.md`, lines 271-298):
  names `tests/encoding.rs`, `tests/decoding.rs`, and
  `tests/proptest_round_trip.rs` (with count "7 tests"). Does not name
  `tests/oracle.rs` (the ADR 0008 differential oracle test) or
  `src/error.rs` inline tests.
- **Actual test counts**:
  - `tests/encoding.rs` (152 tests): per-encoder-method shape
    assertions.
  - `tests/decoding.rs` (122 tests): happy paths and typed-error paths
    for all parse functions.
  - `tests/oracle.rs` (1 test): ADR 0008 oracle against the committed
    `system_info_oracle.toml` (21 scenarios).
  - `tests/proptest_round_trip.rs` (7 proptest blocks): round-trip
    property tests -- count matches scope doc claim.
  - `src/error.rs` (4 tests): per-`SystemInfoError` variant `Display`
    and `From` coverage.
- **Severity**: drift (`tests/oracle.rs` unnamed in strategy despite
  being the load-bearing ADR 0008 test; no counts given for encoding.rs
  or decoding.rs; 4 inline tests absent).
- **Resolution**: Add counts to `tests/encoding.rs` (152) and
  `tests/decoding.rs` (122). Add a line for `tests/oracle.rs` (1 test,
  ADR 0008 oracle, 21 scenarios). Add an inline bullet:
  "`src/error.rs` (4 tests): per-variant `Display` / `From` coverage."

No `#[ignore]`. ADR 0008 oracle present and correctly stated in DoD.
No fabricated stubs.

### erly-tracer-client

**Finding 10: Test strategy describes tests by type without naming test
files or counts; `tests/timeouts.rs` (2 tests) has no corresponding
strategy description.**

- **Test strategy** (`docs/crates/erly-tracer-client.md`, lines
  251-273): three bullets -- "Cursor-based unit tests" (maps loosely to
  `tests/framing.rs`), "Per-error-variant unit tests" (also
  `tests/framing.rs`), "In-process TcpListener integration test" (maps
  to `tests/tcp.rs`). No file names, no counts.
- **Actual test files and counts**:
  - `tests/framing.rs` (12 tests): cursor-based unit tests and per-
    error-variant paths (truncated header/body, oversized frame, unknown
    op, clean EOF, iterator-stops-after-error).
  - `tests/tcp.rs` (1 test): in-process `TcpListener` integration test.
  - `tests/timeouts.rs` (2 tests): `TracerClientBuilder` connect-timeout
    and read-timeout behavioural tests. No description in test strategy.
- **Severity**: drift (no file names or counts for any test file;
  `tests/timeouts.rs` has no corresponding strategy bullet at all).
- **Resolution**: Replace category bullets with file-level entries:
  `tests/framing.rs` (12), `tests/tcp.rs` (1), and add a new bullet for
  `tests/timeouts.rs` (2 tests): builder `connect_timeout` and
  `read_timeout` behavioural assertions.

No `#[ignore]`. ADR 0016 oracle carve-out correctly stated. No
fabricated stubs.

### erly-ttb

**Finding 11: Test strategy describes categories without naming test
files or counts.**

- **Test strategy** (`docs/crates/erly-ttb.md`, lines 501-515): four
  bullets -- "Unit tests" (per-error-variant, `.ti` blobs), "Real
  fixtures" (two session directories), "Differential oracle" (ADR 0008
  / 0010), "Property tests" (arbitrary bytes, `parse_metadata`). No
  file names, no counts.
- **Actual test files and counts**:
  - `tests/unit.rs` (27 tests): per-error-variant tests using hand-
    corrupted `.ti` blobs; per-variant integrity unit tests for missing
    trace file, malformed framing, multi-node merge, pid-info enrichment.
  - `tests/oracle.rs` (1 test): ADR 0008 / 0010 differential oracle
    against `tests/fixtures/ttb_oracle.toml`.
  - `tests/properties.rs` (1 proptest block): arbitrary-bytes
    `parse_metadata` fuzz-in-proptest.
- **Severity**: drift (no file names or counts for any of the three
  test files; 27-test `unit.rs` is the dominant coverage and unnamed).
- **Resolution**: Replace category bullets with file-level entries:
  `tests/unit.rs` (27), `tests/oracle.rs` (1, ADR 0008/0010 oracle),
  `tests/properties.rs` (1 proptest block).

No `#[ignore]`. No inline tests in `src/`. ADR 0008 / 0010 oracle
posture correctly stated. No fabricated stubs.

## Cross-crate patterns

### No-count and no-filename test strategy (dominant pattern continues)

Findings 4, 7, 8, 10, 11 all show the same root cause from prior
batches: the test strategy section exists but describes categories
without naming actual test files or giving counts. This batch:
erly-project (5 files, 77 total tests unnamed), erly-release (7 files,
55 total tests unnamed), erly-relup (5 files, 73 total tests unnamed),
erly-tracer-client (3 files, 15 total tests unnamed), erly-ttb (3 files,
29 total tests unnamed).

### No `## Test strategy` section (io-lib)

Finding 2 shows the same "DoD-only documentation" pattern from prior
batches (anchor-tokio in batch 11, file-host-{blocking,tokio} in
earlier batches). A crate this complete -- ADR 0008 oracle, committed
fixtures, API and error tests -- deserves its own `## Test strategy`
section rather than DoD bullets.

### Inline tests in `src/*.rs` absent from test strategy (pattern continues)

Findings 1, 3, 6, 7, 9, 10 repeat the dominant pattern from batches
2-11: inline tests in `src/` files are absent from the scope-doc test
strategy. This batch: global-tokio (8 in `src/error.rs`), port-info (5
in `src/error.rs`), project-probe (12 across `src/latin1_escape.rs` and
`src/rebar3.rs`), release (5 in `src/walk.rs`), system-info (4 in
`src/error.rs`). The walk.rs instance is especially notable: path-role
classification is correctness-significant for the tarball security model.

### Undescribed test file (erly-tracer-client `timeouts.rs`)

Finding 10 identifies a test file with no corresponding strategy
description at all, not merely uncounted. The timeout-builder tests are
the only coverage for the `TracerClientBuilder` API surface. This is the
strongest instance of the pattern in this batch.

## Summary

| Severity | Count |
|----------|-------|
| Blocker  | 0     |
| Drift    | 11    |
| Cosmetic | 2     |

**Drift findings:**

1. `erly-global-tokio` -- DoD and test strategy mention inline tests by
   content but give no count (8); `tests/reply_unwrapping.rs` also
   uncounted (12).

2. `erly-io-lib` -- no `## Test strategy` section; 2 test files
   totalling 11 tests unnamed and uncounted.

3. `erly-port-info` -- test strategy names 2 files but no counts; 5
   inline tests in `src/error.rs` absent.

4. `erly-project` -- test strategy describes categories; 2 external
   test files and 45 inline tests across `src/gleam.rs`,
   `src/rebar3.rs`, `src/mix.rs` unnamed and uncounted.

5. `erly-project-lock` -- test strategy names all 3 test files but
   gives no counts for any.

6. `erly-project-probe` -- test strategy gives no counts; `tests/
   parse.rs` named only by implication; 12 inline tests across
   `src/latin1_escape.rs` and `src/rebar3.rs` absent.

7. `erly-release` -- test strategy describes categories; 6 external
   test files and 5 inline tests in `src/walk.rs` unnamed and
   uncounted.

8. `erly-relup` -- test strategy describes categories; 5 external test
   files totalling 73 tests unnamed and uncounted.

9. `erly-system-info` -- test strategy missing `tests/oracle.rs` and
   counts for encoding (152) / decoding (122); 4 inline tests in
   `src/error.rs` absent.

10. `erly-tracer-client` -- test strategy describes types but names no
    files; `tests/timeouts.rs` (2 tests) has no corresponding description
    at all.

11. `erly-ttb` -- test strategy describes categories; 3 test files
    totalling 29 tests unnamed and uncounted.

**Cosmetic findings:**

- `erly-pg-host-blocking` -- `## Test coverage` naming rather than
  `## Test strategy`; content is accurate and more detailed than typical.
- `erly-pg-host-tokio` -- same naming divergence.

**Clean crates (no findings):**

- `erly-pg-host-blocking` -- 3 integration tests named accurately by
  function; count correct.
- `erly-pg-host-tokio` -- 5 async integration tests named accurately by
  function; count correct.
- `erly-pg-tokio` -- DoD and test strategy both name test files with
  accurate counts (12 async + 8 inline); oracle posture correct.

## Cross-cutting observations

**Strong positives:**

- No `#[ignore]` attributes in any of the 14 crates. Self-skip
  discipline correct throughout.
- Oracle discipline correct in all crates: ADR 0008 oracles present for
  `erly-io-lib` (api.rs + committed oracle.toml), `erly-system-info`
  (oracle.toml, 21 scenarios), `erly-ttb` (oracle.toml); ADR 0010
  inherit posture correctly applied for `erly-project` (no oracle; real
  fixtures pin behaviour), `erly-project-lock` (inherits from erly-erl-
  term / erly-source), `erly-relup` (inherits from erly-etf / erly-erl-
  term); ADR 0016 carve-out correctly applied for `erly-port-info`
  (integration test in blocking sibling), `erly-pg-tokio` (blocking
  sibling's realotp covers the wire boundary), `erly-tracer-client`
  (oracle owned by erly-trace-events); ADR 0036 correctly applied for
  `erly-pg-host-{blocking,tokio}` (inherit from pg-host-core).
- No fabricated stubs in any crate.
- Self-skip discipline correct in `erly-project-probe/tests/live.rs`:
  uses `tool_available(name)` returning early without panic.

## Saturation note

This batch completes axis-3 coverage. Total count:

- Crates in workspace: 149 (148 crates + xtask; xtask excluded as a
  build tool, not a library crate).
- Crates audited across batches 1-12: 149.
- Crates with no findings: approximately 40 across all batches.

**Recommendation:** Axis 3 has reached coverage saturation. Future
audits should re-sweep the same crates if drift accumulates (scope docs
are living documents and inline-test counts change as features land), OR
focus on the cross-cutting per-pattern audits that this session has
surfaced:
- The "no counts / no file names" pattern is present in roughly 60% of
  crates and has never been fixed; a targeted fix sweep (one subagent
  per crate, scope-doc edit only, no code changes) would close the
  backlog systematically.
- The "inline `src/*.rs` tests absent from test strategy" pattern
  appears in roughly 50% of crates. Adding a per-crate inline-test
  inventory pass would close this cleanly.
Both are mechanical, low-risk scope-doc edits appropriate for a parallel
subagent dispatch.
