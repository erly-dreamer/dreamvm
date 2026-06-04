# Test-discipline sweep -- axis-3 batch 2, 2026-06

Twelve-crate slice. Continues from batch 1 (which covered etf,
node-blocking, erldist-blocking, supervisor-blocking, cluster-mutate,
eprof-blocking, fprof-blocking, cover-blocking, cluster, types,
app-runtime-blocking, rpc).

## Methodology

Same as batch 1:

1. Listed all test files (`find crates/<name>/tests -name "*.rs"`) and
   source files containing `#[cfg(test)]` blocks.
2. Scanned for `#[ignore]` attributes -- both bare and annotated.
3. Checked self-skip discipline: realotp / live tests should use
   `OtpFixture::start` returning `None` (or an inline availability probe),
   not `#[ignore]`.
4. Verified round-trip property tests exist for encode/decode pairs.
5. Verified oracle coverage (ADR 0008) for format/protocol crates.
6. Checked for fabricated stub returns.
7. Verified scope-doc DoD and test-strategy claims match what actually
   ships in the test files, including file names.
8. Spot-checked lifecycle and wire-encoding tests for coverage gaps.

## Findings

### erly-erldist-tls-blocking

**Finding 1: Scope-doc claims `#[ignore]`-gated realotp test; actual
test uses self-skip. Stale filename reference in test strategy.**

- **DoD** (`docs/crates/erly-erldist-tls-blocking.md`, line 907-908)
  claims: "Real-OTP integration test at
  `crates/erly-erldist-tls-blocking/tests/realotp.rs`:
  `#[ignore]`-gated; starts a real `epmd` daemon..."
- **Test strategy** (line 956-957) repeats the claim:
  "`tests/realotp.rs` -- `#[ignore]` by default."
- **Code**: `tests/realotp.rs` has no `#[ignore]` attribute anywhere.
  It uses the canonical self-skip pattern -- `OtpFixture::start`
  returning `None => return` -- which runs by default in `cargo test`
  and self-skips when the toolchain is absent. The project's
  test-discipline doc explicitly bans `#[ignore]` for realotp tests
  in favour of this pattern.
- Additionally, the test strategy names the in-process unit test file
  as `tests/test_tls_dist.rs` (line 928) but the actual file is
  `tests/unit.rs`. Neither `tests/waker.rs` nor `tests/adapter_swap.rs`
  are mentioned in the scope doc.
- **Severity**: drift (scope-doc overclaims a deprecated gate pattern;
  the actual tests are correctly self-skipping and therefore run in
  standard preflight, which is better -- but the doc description is
  wrong).
- **Resolution**: Update the DoD to remove "`#[ignore]`-gated" and
  replace with the self-skip description. Update the test strategy to
  use the correct filename `tests/unit.rs`, and note the existence of
  `tests/waker.rs` (ADR 0030 waker interruption) and
  `tests/adapter_swap.rs` (transport-swap parity).

### erly-erldist (sans-io)

**Finding 2: Scope-doc test-strategy references nonexistent file
`tests/erldist_unit.rs`.**

- **Test strategy** (`docs/crates/erly-erldist.md`, line 1323) says:
  "**Unit tests.** `tests/erldist_unit.rs`."
- **Code**: the actual crate has `tests/handshake_unit.rs` and
  `tests/connection_unit.rs`; no `tests/erldist_unit.rs` exists.
  Later in the scope doc (line 1642) the correct name
  `connection_unit.rs` is used, so only the test-strategy header
  reference is stale.
- **Severity**: cosmetic (the coverage itself is complete and correctly
  described; only the filename cited in the bullet is wrong).
- **Resolution**: Update test strategy line 1323: change
  "`tests/erldist_unit.rs`" to "`tests/handshake_unit.rs` and
  `tests/connection_unit.rs`."

No other findings in this crate. Oracle coverage is exemplary: both
decode-direction (`erldist_oracle_matches_our_state_machine`) and
encode-direction (`erldist_encoder_matches_otp_wire_bytes`) are
present. Round-trip property tests cover all 39 `DistMessage` variant
combinations. No `#[ignore]`.

### erly-rpc-blocking

**No findings.** Tests:

- `tests/drive.rs`: 8 tests covering all four `drive()` exit paths
  (reply, timeout, node-down, adapter-error) plus cancellation-state
  safety and `channel_close_after_send` ordering.
- `tests/unit.rs`: 10 tests covering `BlockingClient` lifecycle, all
  `BlockingError` variant mappings, and the poll-failing adapter path.
- No `#[ignore]`. No oracle (correctly omitted: this crate is a driver
  tier, not a format/protocol crate -- the test strategy explains this
  explicitly).

### erly-rpc-tokio

**Finding 3: Scope-doc test strategy lists "OtpFixture integration via
`erly-erldist-tokio` adapter" but no realotp test exists and no deferred
entry explains the absence.**

- **Test strategy** (`docs/crates/erly-rpc-tokio.md`, line 319) lists
  "OtpFixture integration via `erly-erldist-tokio` adapter" as a
  test-strategy bullet alongside the others.
- **Code**: `tests/driver_tests.rs` is the only test file; it contains
  12 `#[tokio::test]` functions, all driven via `MockAsyncAdapter`. No
  realotp test exists.
- **DoD** does not have a checked-or-deferred entry for this coverage,
  so the bullet reads as a present claim.
- Note: this crate is a driver tier (not a format/protocol crate) and
  live OTP differential coverage is provided by the higher stack
  (`erly-erldist-tokio`'s `sibling_equivalence_oracle` test already
  connects to a real OTP peer). The absence of a per-driver realotp
  test is defensible, but the test strategy should either remove the
  bullet or mark it "exercised at the stack level by
  `erly-erldist-tokio`" to avoid the overclaim.
- **Severity**: cosmetic (the live coverage exists higher up; the
  scope-doc language overstates what ships in this crate's own test
  suite).
- **Resolution**: Update test strategy to clarify the coverage is
  indirect, via `erly-erldist-tokio`'s realotp suite, or add a note
  explaining that a dedicated per-driver realotp test is deferred.

Other tests in this crate are correct: 12 async tests covering
multi-pending dispatch, cancellation safety at every await point,
driver-panic isolation, adapter-error propagation, bounded-drain
correctness, and reply-wins-over-close semantics. No `#[ignore]`.

### erly-otp-harness

**Finding 4: Scope-doc claims "No `tests/` directory of its own"; the
crate has had 5 test files for some time.**

- **Test strategy** (`docs/crates/erly-otp-harness.md`) says:
  "**No `tests/` directory of its own.** This crate's contract is
  exercised by every consumer's `tests/`..."
- **Code**: `crates/erly-otp-harness/tests/` exists and contains
  five files: `companion_library.rs`, `compile_and_load.rs`,
  `start_cluster.rs`, `with_coverage_support.rs`, `with_tls.rs`.
  All five use the canonical `OtpFixture::start` self-skip; all five
  exercise harness-specific features (companion library loading, TLS
  fixture boot, cluster fixture, coverage support, compile-and-load).
- **Severity**: drift (scope doc's test strategy section is factually
  wrong; the tests are correctly written and appropriately placed, but
  the scope doc was not updated when they were added).
- **Resolution**: Update the test-strategy section to describe the five
  integration tests and remove the "No `tests/` directory" claim.

No other findings. Inline tests in `src/mock.rs` (25 `#[test]`) and
`src/mock_async.rs` (7 `#[tokio::test]`) cover mock behavior per mode.
No `#[ignore]`.

### erly-supervisor (sans-io)

**No findings.** Test suite is correct and complete for a BIF codec crate:

- `tests/encoding.rs`: 38 tests, one per encoder function and per
  argument-encoding variant.
- `tests/decoding.rs`: 80 tests, per-verb decoder + per-error-variant
  coverage including `BadRpc` detection on every `parse_*_reply`.
- `tests/proptest_round_trip.rs`: 3 proptest cases (256 each) covering
  the three BIF decoders: `which_children`, `count_children`,
  `get_childspec`. Generators cover all variant combinations.
- No `#[ignore]`. No oracle (correctly omitted: this is a BIF-codec
  sans-io crate; oracle lives in `erly-erldist` / `erly-rpc`; ADR 0016
  adapter-crate carve-out).

### erly-genserver-blocking

**No findings.** Single test file `tests/drive_loop.rs` with 8 tests
against a real `erly-node-blocking` Node over an in-process dist
handshake (no mock adapter). Coverage is appropriate: the scope doc
explicitly explains why a differential oracle does not apply (no remote
OTP gen_server to diff against at this tier in isolation; live
differential is provided by composition into higher-level tests). No
`#[ignore]`. Callback-dispatch isolation tests live in
`erly-genserver-core/tests/callback_dispatch.rs` as the scope doc
notes.

### erly-cluster-fanout

**No findings.** Test surface is appropriate and complete:

- `tests/unit.rs`: 22 tests, no I/O; `FleetResult` bookkeeping,
  `FleetError` variants, `HealthFingerprint`, `PartitionView`.
- `tests/mock_pool.rs`: 10 tests; `Pool<MockAdapter>` driving `fan_out`
  and verifying per-target outcome routing.
- `tests/realotp.rs`: 5 tests; three-node OTP fixture cluster with
  `epmd_available()`/`erl_available()` self-skip; `TEST_SERIAL_LOCK`
  serializes tests to prevent contention from simultaneous 3-node setups
  under workspace-parallel preflight. Good documentation of the
  budget tuning (60s per-RPC ceiling).
- Inline test in `src/session.rs` for reconnect_within_window worker
  Rpc correctness.
- No `#[ignore]`. ADR 0016 oracle carve-out correctly cited.

### erly-dist-pool-blocking

**No findings.** Test surface is appropriate:

- `tests/lifecycle.rs`: 16 tests covering state-machine transitions,
  reconnect policy, `PoolEvent` emission, `fan_out` failure isolation,
  `with_peer`, `poll_events`. Deadline-loop discipline for worker-thread
  state transitions (30s budget to absorb parallel-load scheduler jitter).
- `tests/realotp.rs`: 2 tests with `epmd_available()`/`erl_available()`
  self-skip; two-peer and reconnect scenarios.
- Inline test in `src/pool.rs` for `nodedown_reason` 1:1 mapping.
- No `#[ignore]`. ADR 0016 oracle carve-out correctly cited.

### erly-erldist-tokio

**No findings.** Test surface is complete for an async adapter crate:

- `tests/unit.rs`: 8 `#[tokio::test]` tests, in-process scripted
  harness (no OTP toolchain required); covers handshake paths, error
  variants, dynamic naming, listener accept and predicate.
- `tests/realotp.rs`: 9 `#[tokio::test]` tests with `OtpFixture::start`
  self-skip; includes `sibling_equivalence_oracle` (connects both
  blocking and tokio adapters to the same peer and compares post-handshake
  state -- the correct sibling-equivalence pattern for an async adapter
  sibling).
- No `#[ignore]`. ADR 0016 oracle carve-out correctly cited (adapter
  inherits `erly-erldist`'s oracle).

### erly-erldist-tls-tokio

**No findings.** Test surface is correct:

- `tests/unit.rs`: 13 `#[tokio::test]` tests; in-process TLS harness
  with `rcgen` test certs; covers insecure/ServerAuth/mTLS modes,
  `check_ip` rejection, dynamic naming, tick attribution, lifecycle
  events, `health_check` non-losing semantics.
- Inline tests in `src/connection.rs` (2 `#[test]`) for tick-counting
  correctness and message-surfacing invariants.
- OTP-live TLS integration test deferred with an explicit engineering
  reason (harness TLS fixture support not yet wired for TLS peers).
- Sibling-equivalence DoD item confirmed by code review rather than a
  dedicated test -- consistent with the pattern used in
  `erly-erldist-tls-blocking`.
- No `#[ignore]`.

### erly-anchor

**No findings.** Standard phase-9.5 BIF-client test stack:

- `tests/realotp.rs`: 3 tests; `epmd_available()`/`erl_available()`
  self-skip; all three anchor scenarios (drop-cleanup, explicit
  `cleanup_now`, `dismiss`-without-cleanup).
- `tests/lifecycle.rs`: 6 tests; `MockAdapter` lifecycle covering
  happy paths and version-mismatch paths.
- `tests/reply_unwrapping.rs`: 16 tests; reply envelope shapes and
  error variants.
- Inline tests in `src/decoding.rs` (29 `#[test]`) and `src/encoding.rs`
  (7 `#[test]`) for per-function coverage.
- `is_badrpc` discipline correctly applied: `src/decoding.rs` imports
  `erly_rpc::is_badrpc` and calls it before pattern-matching the
  success shape.
- No `#[ignore]`.

## Summary

| Severity | Count |
|----------|-------|
| Blocker  | 0     |
| Drift    | 2     |
| Cosmetic | 2     |

**Drift findings:**

1. `erly-erldist-tls-blocking` -- scope-doc DoD and test-strategy both
   claim the realotp test is `#[ignore]`-gated; the actual test uses the
   self-skip pattern (correct, per discipline). Test strategy also
   references a nonexistent filename `tests/test_tls_dist.rs` (actual:
   `tests/unit.rs`); `tests/waker.rs` and `tests/adapter_swap.rs` are
   unmentioned.
2. `erly-otp-harness` -- scope-doc test-strategy claims "No `tests/`
   directory of its own" but the crate ships 5 integration tests
   exercising harness-specific features (TLS fixture, cluster fixture,
   coverage support, companion library, compile-and-load).

**Cosmetic findings:**

3. `erly-erldist` -- test-strategy cites `tests/erldist_unit.rs`; actual
   files are `tests/handshake_unit.rs` and `tests/connection_unit.rs`.
4. `erly-rpc-tokio` -- test-strategy bullet "OtpFixture integration via
   `erly-erldist-tokio` adapter" is unqualified but no realotp test
   exists in this crate; no deferred entry explains the absence. Live
   coverage is provided by the higher stack (`erly-erldist-tokio`'s
   `sibling_equivalence_oracle`).

## Cross-cutting patterns observed

**Strong positives:**

- `#[ignore]` is absent from all 12 crates. The self-skip discipline
  (`OtpFixture::start` returning `None => return`, or inline
  `epmd_available()`/`erl_available()` guards) is uniform across every
  realotp test in the batch.
- BIF-codec crates (`erly-supervisor`, `erly-anchor`) correctly apply
  `is_badrpc` discipline: `erly_rpc::is_badrpc` is imported and called
  before any success-shape match in all `parse_*_reply` functions.
- Mock tests uniformly use `erly_otp_harness::mock::MockAdapter` (no
  per-crate `RecordingAdapter` clones found).
- Oracle posture for adapter crates is consistently and correctly cited:
  every adapter-tier crate (erldist-blocking sibling, erldist-tokio,
  erldist-tls-blocking, erldist-tls-tokio, rpc-blocking, rpc-tokio,
  cluster-fanout, dist-pool-blocking, anchor) cites ADR 0016 and omits
  the oracle TOML; the oracle lives in `erly-erldist` and `erly-rpc`.
- Deadline-loop discipline is in place: `erly-cluster-fanout` and
  `erly-dist-pool-blocking` both use generous polling budgets (60s and
  30s respectively) with documented rationale for absorbing
  workspace-parallel scheduler jitter.

**Scope-doc maintenance gap:**

- All four findings are scope-doc text drifting from implementation:
  two stale filename references, one stale `#[ignore]` claim, and one
  claim about a nonexistent test directory. The pattern is consistent
  with what the periodic-audit checklist calls "widening without
  syncing the scope-doc" -- test files were added or migrated but the
  scope doc was not updated at the same time. In this batch the gap is
  exclusively cosmetic/drift severity (no missing coverage), but the
  pattern should be called out so briefs can enforce the scope-doc sync
  discipline.
