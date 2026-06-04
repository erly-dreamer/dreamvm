# Test-discipline sweep -- axis-3 batch 10, 2026-06

Twelve-crate slice: the code BIF triplet (sans-io codec, blocking client,
tokio client), the global BIF pair (sans-io codec, blocking client), the
pg BIF pair (sans-io codec, blocking client), the io-host bridge pair
(blocking, tokio), the file-host bridge pair (blocking, tokio), and the
port-info blocking client. Continues from batches 1-9.

## Slice

erly-code, erly-code-blocking, erly-code-tokio,
erly-global, erly-global-blocking,
erly-pg, erly-pg-blocking,
erly-io-host-blocking, erly-io-host-tokio,
erly-file-host-blocking, erly-file-host-tokio,
erly-port-info-blocking.

## Methodology

Same as batches 1-9:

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

### erly-code

**Finding 1: Test strategy names `tests/decoding.rs` but omits the 58
inline tests in `src/decoding.rs` and 5 inline tests in `src/error.rs`;
no counts are given for `tests/encoding.rs` (30 tests) or
`tests/decoding.rs` (55 tests).**

- **Test strategy** (`docs/crates/erly-code.md`, lines 289-336): four
  bullets (unit tests in `tests/encoding.rs`, unit tests in
  `tests/decoding.rs`, round-trip property tests in
  `tests/proptest_round_trip.rs` with count "7", differential oracle in
  `tests/oracle.rs` with "10 scenarios"). No counts for the external unit
  test files; no mention of inline tests.
- **Actual external test files**:
  - `tests/encoding.rs` (30 tests): per-encoder shape assertions for all
    nine encoders.
  - `tests/decoding.rs` (55 tests): happy-path and typed-error paths for
    all nine parse functions, including `badrpc` routing, `module_status_all`,
    `get_path`, `get_mode`, and a `module_entry` / `code_mode` derive check.
  - `tests/proptest_round_trip.rs` (7 proptest blocks): documented with
    count.
  - `tests/oracle.rs` (1 test, 10 scenarios): documented.
- **Inline tests not mentioned**:
  - `src/decoding.rs` (58 tests): per-parse-function unit tests
    (duplicate coverage at a lower abstraction level) PLUS per-BIF badrpc
    routing tests (2 per BIF: `nodedown` and `exit`-preserving paths) for
    all eight BIFs. These 16 badrpc routing tests are the only tests that
    exercise the badrpc paths for `get_mode`, `get_path`, `purge`,
    `soft_purge`, and `module_status_all` -- the `tests/decoding.rs`
    external file does not carry systematic 2-per-BIF badrpc coverage.
  - `src/error.rs` (5 tests): per-`CodeError` variant `Display` and
    `From` impl coverage.
- **Severity**: drift (63 inline tests carrying the only systematic
  per-BIF badrpc routing coverage are absent from the test strategy; also
  no counts for the two named external unit test files).
- **Resolution**: (1) Add counts to the `tests/encoding.rs` (30) and
  `tests/decoding.rs` (55) bullets. (2) Add a bullet: "Inline decoder
  and badrpc routing tests (`src/decoding.rs`, 58 tests): per-function
  unit cases plus per-BIF `nodedown` and `exit` badrpc routing for all
  eight BIFs." (3) Add a bullet: "Inline error tests (`src/error.rs`, 5
  tests): per-variant `Display` / `From` coverage."

No `#[ignore]`. Oracle discipline correct (ADR 0008). Round-trip
property tests correct. No fabricated stubs.

### erly-code-blocking

**Finding 2: Test strategy does not name test file counts and omits the
7 inline tests in `src/error.rs`.**

- **Test strategy** (`docs/crates/erly-code-blocking.md`, lines 159-189):
  three file bullets (`tests/lifecycle.rs`, `tests/reply_unwrapping.rs`,
  `tests/realotp.rs`) with content descriptions but no counts, plus a
  documented test-gap note. No mention of `src/error.rs`.
- **Actual test counts**:
  - `tests/lifecycle.rs` (7 tests): sequential-calls-send-five-envelopes,
    drop-does-not-send, codec-error-connection-remains-usable,
    send-failure-adapter, peer-returns-constructed-info,
    channel-close-nodedown, unknown-module-status-codec-error.
  - `tests/reply_unwrapping.rs` (25 tests): happy-path drive-loop tests
    for all eight BIFs via MockAdapter, including the critical
    `soft_purge false -> BlockedByProcess` test; malformed-reply and
    timeout paths; all-loaded / get_path / get_mode coverage.
  - `tests/realotp.rs` (3 tests): grouped into
    `code_live_read_verbs_against_real_otp`,
    `code_live_state_inspection_verbs_against_real_otp`,
    `code_live_purge_verbs_against_real_otp`.
  - `src/error.rs` (7 tests): per-`CodeClientError` variant `Display`
    and `From` impl coverage including `from_code_error_lifts_bad_rpc`
    and `from_code_error_non_badrpc_goes_to_codec`.
- **Self-skip**: `tests/realotp.rs` uses `OtpFixture::start` returning
  `None`. Correct discipline.
- **Severity**: drift (7 inline tests for the error type unmentioned;
  no counts for any test file).
- **Resolution**: Add counts to each external test file bullet. Add a
  bullet: "Inline error tests (`src/error.rs`, 7 tests): per-variant
  `Display` / `From` coverage including `BadRpc` lift and codec
  passthrough."

No `#[ignore]`. ADR 0016 oracle carve-out (no committed file). No
fabricated stubs.

### erly-code-tokio

**No findings.** Test strategy (`docs/crates/erly-code-tokio.md`, lines
212-237) names both test locations with correct counts:

- `tests/reply_unwrapping.rs` (11 tests): documented as "11 async tests".
  File has 11 `#[tokio::test]` functions. Descriptions accurate.
- `src/error.rs` (8 tests): documented as "8" with content description.
  File has 8 `#[test]` functions. Correct.

ADR 0016 oracle carve-out correctly stated. No `#[ignore]`. No
fabricated stubs.

### erly-global

**Finding 3: Test strategy names all four external test files but
omits the 2 inline tests in `src/error.rs` and gives no test counts
for any file.**

- **Test strategy** (`docs/crates/erly-global.md`, lines 252-283):
  five bullets (unit tests of decoders, unit tests of encoders, blocking-
  driven invariants delegated to `erly-global-blocking`, real-OTP
  integration delegated to `erly-global-blocking`, differential oracle,
  round-trip property tests). File names are present but counts are
  absent for all four external test files.
- **Actual test counts**:
  - `tests/decoding.rs` (20 tests): per-`parse_*_reply` happy paths
    and typed-error paths.
  - `tests/encoding.rs` (12 tests): per-`encode_*_call` shape assertions.
  - `tests/oracle.rs` (1 test): ADR 0008 differential oracle.
  - `tests/proptest_round_trip.rs` (3 proptest blocks): round-trips for
    `registered_names` and `whereis_name`.
- **Inline tests not mentioned**:
  - `src/error.rs` (2 tests): `unexpected_reply_displays_call_name` and
    `global_error_clone_and_eq`.
- **Severity**: drift (2 inline tests absent; no counts for any file).
- **Resolution**: Add counts for each external test file bullet. Add
  a bullet: "Inline error tests (`src/error.rs`, 2 tests):
  `GlobalError` display and derive correctness."

No `#[ignore]`. Oracle discipline correct (ADR 0008). No fabricated
stubs.

### erly-global-blocking

**Finding 4: Test strategy incorrectly documents `tests/realotp.rs` as
using `#[ignore] by default`; the actual code uses `OtpFixture::start`
returning `None`. Inline tests in `src/error.rs` (7 tests) are also
absent.**

- **Test strategy** (`docs/crates/erly-global-blocking.md`, lines
  176-194): two bullets. The second bullet (line 185) reads:
  "Real-OTP integration test (`tests/realotp.rs`, `#[ignore]` by
  default)..."
- **Actual code**: `crates/erly-global-blocking/tests/realotp.rs` uses
  `OtpFixture::start(&spec)` returning `None` when `epmd`/`erl` are
  absent. No `#[ignore]` attribute exists in the file. The self-skip
  mechanism is the correct OtpFixture discipline, not `#[ignore]`.
- **Inline tests not mentioned**:
  - `src/error.rs` (7 tests): per-`GlobalClientError` variant `Display`
    and `From` impl coverage including `from_global_error_lifts_bad_rpc`,
    `from_global_error_flattens_unexpected_reply`, and
    `connect_error_displays_source_message`.
- **Test counts**: not given for any file (`lifecycle.rs` has 7 tests,
  `reply_unwrapping.rs` has 12 tests, `realotp.rs` has 1 test).
- **Severity**: drift (the `#[ignore]` claim is factually wrong and
  conflicts with the project discipline described in CLAUDE.md;
  7 inline tests absent; no counts).
- **Resolution**: (1) Replace "`#[ignore]` by default" with "Self-skips
  via `OtpFixture::start` returning `None` when `epmd`/`erl` absent."
  (2) Add counts. (3) Add a bullet for `src/error.rs` (7 tests).

No `#[ignore]` in the actual code. ADR 0016 oracle carve-out correctly
stated. No fabricated stubs.

### erly-pg

**Finding 5: Test strategy names all four external test files but omits
the 10 inline tests in `src/error.rs` and gives no test counts.**

- **Test strategy** (`docs/crates/erly-pg.md`, lines 297-329): five
  bullets (unit tests of decoders, unit tests of encoders, blocking-
  driven invariants delegated, real-OTP integration delegated,
  differential oracle with "9 scenarios" count, round-trip property
  tests). Only the oracle bullet gives a count.
- **Actual test counts**:
  - `tests/decoding.rs` (23 tests): per-`parse_*_reply` happy paths
    and typed-error paths.
  - `tests/encoding.rs` (15 tests): per-`encode_*_call` shape assertions.
  - `tests/oracle.rs` (1 test): ADR 0008 differential oracle,
    9 scenarios.
  - `tests/proptest_round_trip.rs` (3 proptest blocks): round-trips for
    `which_groups`, `get_members`, `get_local_members`.
- **Inline tests not mentioned**:
  - `src/error.rs` (10 tests): per-`PgError` variant display, and
    `TermDescription`-family display tests (atom, integer, tuple, nil,
    list, binary, pid, plus `term_description_display_variants`).
- **Severity**: drift (10 inline tests absent; no counts for three of
  four named external files).
- **Resolution**: Add counts for each external test file bullet. Add a
  bullet: "Inline error and term-description tests (`src/error.rs`, 10
  tests): per-variant display and `TermDescription` variant rendering."

No `#[ignore]`. Oracle discipline correct (ADR 0008). No fabricated
stubs.

### erly-pg-blocking

**Finding 6: Test strategy names all three external test files but
omits the 8 inline tests in `src/error.rs` and gives no test counts.**

- **Test strategy** (`docs/crates/erly-pg-blocking.md`, lines 187-206):
  two bullets (`tests/lifecycle.rs` + `tests/reply_unwrapping.rs`, and
  `tests/realotp.rs`) with descriptions but no counts. No mention of
  `src/error.rs`.
- **Actual test counts**:
  - `tests/lifecycle.rs` (6 tests): sequential-calls-reentrant,
    drop-no-envelope, send-failure, decode-error-recovery, channel-close,
    peer-accessor.
  - `tests/reply_unwrapping.rs` (12 tests): per-BIF happy paths plus
    malformed-reply and adapter-error paths for `which_groups`,
    `get_members`, `get_local_members`.
  - `tests/realotp.rs` (1 test): end-to-end against OtpFixture.
  - `src/error.rs` (8 tests): per-`PgClientError` variant `Display`
    and `From` impl coverage including `from_pg_error_lifts_bad_rpc`,
    `from_pg_error_flattens_unexpected_reply`,
    `from_pg_error_flattens_decode_member`, and
    `connect_error_displays_source_message`.
- **Self-skip**: `tests/realotp.rs` uses `OtpFixture::start` returning
  `None`. Correct discipline.
- **Severity**: drift (8 inline tests absent; no counts for any file).
- **Resolution**: Add counts. Add a bullet: "Inline error tests
  (`src/error.rs`, 8 tests): per-variant `Display` / `From` coverage."

No `#[ignore]`. ADR 0016 oracle carve-out correctly stated. No
fabricated stubs.

### erly-io-host-blocking

**Finding 7: Test strategy names both test files but gives no counts;
22 tests in `tests/io_host.rs` and 1 in `tests/realotp.rs` are
undocumented in terms of count.**

- **Test strategy** (`docs/crates/erly-io-host-blocking.md`, lines
  132-139): two bullets (`tests/io_host.rs` with description,
  `tests/realotp.rs` with description). No counts given.
- **Actual test counts**:
  - `tests/io_host.rs` (22 tests): registration, put_chars (charlist,
    binary, format, ANSI), unsupported requests, nested iolists, latin1
    binary, batch short-circuit, re-registration, MFA format failure,
    chardata failure, double-registration failure.
  - `tests/realotp.rs` (1 test): OTP peer issues `io_request` via
    `io_ansi:fwrite`; sink text asserted.
- **No inline tests**: confirmed absent from `src/`.
- **Severity**: drift (no counts; description-only strategy with no
  numerical anchor for coverage verification).
- **Resolution**: Add counts to each bullet: `tests/io_host.rs`
  (22 tests) and `tests/realotp.rs` (1 test).

No `#[ignore]`. Self-skip in `tests/realotp.rs` uses `OtpFixture::start`
returning `None`. ADR 0036 oracle posture correctly stated. No fabricated
stubs.

### erly-io-host-tokio

**Finding 8: Test strategy names both test files but gives no counts;
20 tests in `tests/io_host.rs` and 1 in `tests/realotp.rs` are
undocumented in terms of count.**

- **Test strategy** (`docs/crates/erly-io-host-tokio.md`, lines
  151-164): two bullets with descriptions but no counts. Structure
  mirrors the blocking sibling.
- **Actual test counts**:
  - `tests/io_host.rs` (20 `#[tokio::test]` functions): same scenario
    coverage as the blocking sibling (registration, put_chars variants,
    nested iolists, latin1, batch, re-registration, MFA format failure,
    chardata failure).
  - `tests/realotp.rs` (1 `#[tokio::test(flavor = "multi_thread",
    worker_threads = 2)]` function): OTP peer issues `io_request` via
    `io:format/2`; sink text asserted.
- **No inline tests**: confirmed absent from `src/`.
- **Severity**: drift (same count-omission gap as Finding 7 in the
  blocking sibling).
- **Resolution**: Add counts: `tests/io_host.rs` (20 tests),
  `tests/realotp.rs` (1 test).

No `#[ignore]`. Self-skip in `tests/realotp.rs` uses `OtpFixture::start`
returning `None`. ADR 0036 oracle posture correctly stated. No fabricated
stubs.

### erly-file-host-blocking

**Finding 9: Scope doc has no `## Test strategy` section; 8 integration
tests in `tests/blocking_host.rs` are mentioned only in a single DoD
bullet without test counts or content description.**

- **Sections present**: `## What this crate is`, `## Blocking-node
  gen_call delivery path`, `## Reply path`, `## Definition of done`,
  `## Performance budget`, `## Runtime stance`, `## Out of scope`,
  `## Open questions`. No `## Test strategy` section.
- **DoD** (line 59): "Integration tests against a real `erly-node-blocking`
  `Node`, exercising the event delivery and reply paths end-to-end." No
  filename, no count, no per-test description.
- **Actual test file**:
  - `tests/blocking_host.rs` (8 tests): `with_substrate_registers_file_server_2`,
    `with_substrate_fails_on_double_registration`,
    `handle_mailbox_event_read_file_ok_returns_ok`,
    `handle_mailbox_event_read_file_enoent_returns_ok`,
    `handle_mailbox_event_non_gencall_is_noop`,
    `send_to_named_host_delivers_message_event_locally`,
    `handle_mailbox_event_list_dir_returns_ok`,
    `handle_mailbox_event_get_cwd_returns_ok`. These drive the bridge
    with a real `erly-node-blocking::Node` (no live OTP peer needed;
    no self-skip required). No inline tests in `src/`.
- **Severity**: drift (missing dedicated `## Test strategy` section;
  the DoD entry is the only documentation of the test surface and gives
  neither filename, count, nor per-test content; the same structural
  gap is present in the tokio sibling).
- **Resolution**: Add a `## Test strategy` section naming
  `tests/blocking_host.rs` (8 tests) with per-test bullet descriptions.

No `#[ignore]`. No live OTP dependency (real `Node`, no `OtpFixture`).
ADR 0036 oracle posture inherited from `erly-file-host-core`. No
fabricated stubs.

### erly-file-host-tokio

**Finding 10: Scope doc has no `## Test strategy` section; 8 async
integration tests in `tests/tokio_host.rs` are mentioned only in a
single DoD bullet without test counts or content description.**

- **Sections present**: `## What this crate is`, `## Key asymmetry vs
  the blocking bridge`, `## with_substrate construction pattern`,
  `## Reply path`, `## Future: spawn_blocking offload`,
  `## Definition of done`, `## Performance budget`, `## Runtime stance`,
  `## Out of scope`, `## Open questions`. No `## Test strategy` section.
- **DoD** (line 81): "Integration tests against a real `erly-node-tokio`
  `Node`, exercising the async event delivery and reply paths end-to-end."
  No filename, no count.
- **Actual test file**:
  - `tests/tokio_host.rs` (8 `#[tokio::test(flavor = "multi_thread")]`
    functions): async equivalents of the blocking sibling's scenarios
    (registration, read_file ok/enoent, non-gen_call noop, local send,
    list_dir, get_cwd). Uses a real `erly-node-tokio::Node`; no live OTP
    peer needed.
- **Severity**: drift (same structural gap as Finding 9 in the blocking
  sibling; missing dedicated `## Test strategy` section).
- **Resolution**: Add a `## Test strategy` section naming
  `tests/tokio_host.rs` (8 `#[tokio::test]` functions) with per-test
  bullet descriptions.

No `#[ignore]`. No live OTP dependency. ADR 0036 oracle posture
inherited. No fabricated stubs.

### erly-port-info-blocking

**Finding 11: Test strategy names all three external test files with
content descriptions but gives no counts; 8 inline tests in
`src/error.rs` are absent.**

- **Test strategy** (`docs/crates/erly-port-info-blocking.md`, lines
  179-193): three bullets (`tests/lifecycle.rs`, `tests/reply_unwrapping.rs`,
  `tests/realotp.rs`) with content descriptions but no counts. No mention
  of `src/error.rs`.
- **Actual test counts**:
  - `tests/lifecycle.rs` (8 tests): reentrant-in-sequence,
    drop-no-envelope, decode-error-recovery, send-failure,
    channel-close-nodedown, PortDead / None signals for `info` and
    `info_item`.
  - `tests/reply_unwrapping.rs` (14 tests): per-BIF happy paths via
    MockAdapter; PortDead routing; malformed-reply; adapter-error paths.
  - `tests/realotp.rs` (1 test): OtpFixture self-skip; `ports()` non-
    empty; `info(port).id` matches `port.id()`; `info_item(port, Id)`
    matches.
  - `src/error.rs` (8 tests): per-`PortInfoClientError` variant `Display`
    and `From` impl coverage including
    `from_port_info_error_lifts_bad_rpc`,
    `from_port_info_error_non_badrpc_goes_to_codec`, and
    `connect_error_displays_source_message`.
- **Self-skip**: `tests/realotp.rs` uses `OtpFixture::start` returning
  `None`. Correct discipline.
- **Severity**: drift (8 inline tests absent; no counts for any file).
- **Resolution**: Add counts. Add a bullet: "Inline error tests
  (`src/error.rs`, 8 tests): per-variant `Display` / `From` coverage."

No `#[ignore]`. ADR 0016 oracle carve-out correctly stated. No
fabricated stubs.

## Cross-crate patterns

### Inline tests in `src/error.rs` absent from test strategy (pattern continues)

Findings 2, 4, 5, 6, 11 repeat the dominant pattern from batches 2-9:
inline tests in `src/*.rs` files are absent from the scope-doc test
strategy. This batch: erly-code-blocking (7), erly-global-blocking (7),
erly-pg (10), erly-pg-blocking (8), erly-port-info-blocking (8). The
root cause is the same template gap identified in prior batches.

### Missing test-strategy section in host bridge crates

Findings 9 and 10 introduce a variant: `erly-file-host-blocking` and
`erly-file-host-tokio` have no `## Test strategy` section at all. Prior
batches found thin strategy sections (without counts); these two crates
lack the section entirely. The `erly-io-host-{blocking,tokio}` siblings
do have a test strategy section (Findings 7-8 are count-only gaps).

### Wrong self-skip mechanism documented (Finding 4)

`erly-global-blocking`'s test strategy states "`#[ignore]` by default"
for `tests/realotp.rs` but the file uses `OtpFixture::start` returning
`None`. This conflicts with the project's self-skip discipline (CLAUDE.md
common-pitfalls). The code is correct; the documentation is wrong.

### Inline badrpc routing tests absent (Finding 1, erly-code)

`src/decoding.rs` in `erly-code` carries 16 badrpc routing tests (2 per
BIF for `nodedown` and `exit`-preserving paths) that are the only
systematic per-BIF badrpc coverage for `get_mode`, `get_path`, `purge`,
`soft_purge`, and `module_status_all`. The external `tests/decoding.rs`
does not have the same systematic per-BIF badrpc coverage. These tests
are invisible from the scope doc.

## Summary

| Severity | Count |
|----------|-------|
| Blocker  | 0     |
| Drift    | 11    |
| Cosmetic | 0     |

**Drift findings:**

1. `erly-code` -- 58 inline tests in `src/decoding.rs` (the only
   per-BIF systematic badrpc routing tests for 5 BIFs) and 5 inline
   tests in `src/error.rs` absent from test strategy; no counts for
   `tests/encoding.rs` (30) or `tests/decoding.rs` (55).

2. `erly-code-blocking` -- 7 inline tests in `src/error.rs` absent
   from test strategy; no counts for any test file.

3. `erly-global` -- 2 inline tests in `src/error.rs` absent; no
   counts for any test file.

4. `erly-global-blocking` -- test strategy claims "`#[ignore]` by
   default" for `tests/realotp.rs` but the file uses `OtpFixture::start`
   returning `None` (correct code, wrong documentation); 7 inline tests
   in `src/error.rs` absent; no counts.

5. `erly-pg` -- 10 inline tests in `src/error.rs` absent; no counts
   for encoding/decoding test files.

6. `erly-pg-blocking` -- 8 inline tests in `src/error.rs` absent;
   no counts for any test file.

7. `erly-io-host-blocking` -- test strategy description only; no counts
   for either test file (`tests/io_host.rs` 22 tests,
   `tests/realotp.rs` 1 test).

8. `erly-io-host-tokio` -- same count-omission gap as Finding 7
   (`tests/io_host.rs` 20 tests, `tests/realotp.rs` 1 test).

9. `erly-file-host-blocking` -- no `## Test strategy` section; 8 tests
   in `tests/blocking_host.rs` documented only by a brief DoD bullet
   with no filename or count.

10. `erly-file-host-tokio` -- no `## Test strategy` section; 8 async
    tests in `tests/tokio_host.rs` documented only by a brief DoD bullet.

11. `erly-port-info-blocking` -- 8 inline tests in `src/error.rs`
    absent; no counts for any test file.

**One clean crate:**

- `erly-code-tokio` -- test strategy names both test locations with
  correct counts (11 and 8 respectively); all discipline correct.

## Cross-cutting observations

**Strong positives:**

- No `#[ignore]` attributes in any of the 12 crates. Self-skip
  discipline is uniformly correct in actual code: `erly-code-blocking`,
  `erly-global-blocking`, `erly-pg-blocking`, `erly-io-host-blocking`,
  `erly-io-host-tokio`, `erly-port-info-blocking` all use
  `OtpFixture::start` returning `None`.
- Oracle discipline is correct throughout: ADR 0008 oracles present for
  both sans-io codec crates that need them (erly-code, erly-global,
  erly-pg); ADR 0016 carve-out correctly stated for all blocking clients;
  ADR 0036 posture correctly stated for host-bridge pairs.
- No fabricated stubs in any crate.
- Round-trip property tests present and correctly described for all
  three sans-io codec crates.

**Scope-doc maintenance gap (pattern continues from batches 2-9):**

Ten of eleven findings are scope-doc text lagging implementation. The
dominant sub-patterns:
- Inline `src/error.rs` tests absent from test strategy: five crates
  (code-blocking, global-blocking, pg, pg-blocking, port-info-blocking).
  Same root cause as batches 2-9.
- Missing `## Test strategy` section: two host-bridge crates
  (file-host-blocking, file-host-tokio). A new variant not seen in
  prior batches.
- Count omissions with no inline gaps: two io-host crates have
  descriptions but no numerical anchors.
- Finding 4 (erly-global-blocking) is the most actionable: the scope
  doc actively claims the wrong self-skip mechanism (`#[ignore]`) in a
  crate whose code is correct. A future reader of only the scope doc
  would be misled about the project discipline.
