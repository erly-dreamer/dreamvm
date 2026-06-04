# Test-discipline sweep -- axis-3 batch 3, 2026-06

Twelve-crate slice: the tokio-runtime tier. Continues from batch 1 (etf,
node-blocking, erldist-blocking, supervisor-blocking, cluster-mutate,
eprof-blocking, fprof-blocking, cover-blocking, cluster, types,
app-runtime-blocking, rpc) and batch 2 (erldist-tls-blocking, erldist
sans-io, rpc-blocking, rpc-tokio, otp-harness, supervisor sans-io,
genserver-blocking, cluster-fanout, dist-pool-blocking, erldist-tokio,
erldist-tls-tokio, anchor).

## Methodology

Same as batches 1 and 2:

1. Listed all test files (`find crates/<name>/tests -name "*.rs"`) and
   source files containing `#[cfg(test)]` blocks.
2. Scanned for `#[ignore]` attributes -- both bare and annotated.
3. Checked self-skip discipline: realotp / live tests should use
   `OtpFixture::start` returning `None`, or inline `epmd_available()`/
   `erl_available()` probes, not `#[ignore]`.
4. Verified round-trip property tests for encode/decode pairs (not
   applicable to pure-driver / adapter-tier crates in this batch).
5. Verified oracle coverage (ADR 0008) for format/protocol crates (N/A;
   all twelve are adapter or application tier).
6. Checked for fabricated stub returns.
7. Verified scope-doc DoD and test-strategy claims match what ships in
   the test files, including file names and test counts.
8. Spot-checked lifecycle and wire-encoding tests for coverage gaps.
9. Checked async-specific test discipline: cancellation-state-safety tests
   (per `docs/stewardship/test-discipline.md` async section),
   `MockAsyncAdapter` usage, sibling-equivalence oracle posture.

## Findings

### erly-cluster-tokio

**No findings.** The richest test surface in the batch:

- `tests/lifecycle.rs` (28 tests): lifecycle invariants, round-trip
  calls, MONITOR_P_EXIT outbound drain, error paths (Adapter, NodeDown,
  NodeDown-with-reason), `map_session_error` mapping invariants (Timeout,
  NodeDown, Cluster, BadRpc), `close()` outbound drain, drive-loop
  deadline for both `drive_inner` and `drive_codec` paths, cancellation-
  safety (dropped future leaves state consistent; subsequent call on new
  client succeeds), all five `drive_codec` methods (net_kernel_state,
  net_ticktime, peer_node_name, globally_registered_names,
  whereis_globally) with happy-path + bad-reply error paths.
- `MockAsyncAdapter` used throughout; no per-crate mock.
- No `#[ignore]`. Real-OTP integration deferred with explicit engineering
  reason (blocking sibling's realotp covers the same codec paths; no
  async-specific OTP scenario has surfaced). ADR 0016 oracle carve-out
  correctly cited.
- DoD claims 28 tests: actual count 28. Match.

### erly-cover-tokio

**No findings.** Standard tokio BIF-client stack, correctly scoped:

- `tests/reply_unwrapping.rs` (23 tests): all native-path arms
  (coverage_support, begin, snapshot, reset, end, snapshot_and_reset),
  per-error-variant coverage, lifecycle envelope assertions, NodeDown,
  peer(), timeout. Correctly sized for a single-crate lifecycle-oriented
  BIF wrapper.
- `src/error.rs` (13 inline tests): per-variant display + From impls.
- Real-OTP integration deferred with explicit engineering reason; no
  `#[ignore]`. Cancellation-state-safety is inherited via `AsyncClient`/
  `erly-rpc-tokio` and the scope doc documents this rather than adding a
  per-method cancellation test -- consistent with the pattern used across
  the other BIF-client tokio crates in this batch.
- ADR 0016 oracle carve-out correctly cited.
- DoD claims "23 tests in reply_unwrapping.rs, 13 in src/error.rs".
  Actual counts: 23 and 13. Match.

### erly-eprof-tokio

**Finding 1: `EprofScope::AllProcesses` two-step expansion path has no
dedicated test -- confirmed gap from batch-1 sibling callout.**

- Batch 1 flagged this gap in `erly-eprof-blocking` (Finding 1) and noted
  "also cross-check whether `erly-eprof-tokio` has the same gap."
- **Code**: `crates/erly-eprof-tokio/src/client.rs` lines 285-290
  implement the `AllProcesses` two-step expansion: `encode_erlang_processes_call()`
  followed by `encode_start_profiling_pids_call(&pids, pattern)`.
- **Tests**: `tests/reply_unwrapping.rs` (28 tests) covers `start_profiling`
  with `EprofScope::Pids` and `EprofScope::Named` paths, but has no test
  exercising `EprofScope::AllProcesses`. The two encoder functions
  (`encode_erlang_processes_call` and `encode_start_profiling_pids_call`)
  have no wire-encoding or lifecycle coverage at the async level.
- **Scope doc**: `docs/crates/erly-eprof-tokio.md` DoD (line ~264) lists
  the 28 reply_unwrapping tests with descriptions that do not mention
  `AllProcesses` -- so unlike the blocking sibling, the tokio scope doc
  does not overclaim coverage of this variant. However, the behavioral
  gap remains: the path exists in production code and is untested at the
  async level.
- **Severity**: drift (variant implementation ships; no golden test for the
  two-step wire expansion path at the async tier; the blocking-sibling gap
  propagated through shared encoder functions at buildout time).
- **Resolution**: Add one test to `tests/reply_unwrapping.rs`:
  `start_profiling_all_processes_expands_pid_list_and_starts`: queue two
  replies (a pid-list for `erlang:processes/0`, then `profiling_started`
  for `start_profiling_pids`); call `start_profiling(EprofScope::AllProcesses,
  pattern)`; assert `Ok(())`. This exercises both encoder calls through the
  async drive loop and ensures the two-step expansion compiles and routes
  correctly. Cross-check the blocking sibling fix as well (batch 1
  Finding 1 remains open).

No other findings. DoD test count claims match actuals (20 in src/, 28 in
tests/). No `#[ignore]`. Real-OTP integration deferred with explicit
engineering reason. Cancellation-state-safety inherited from
`AsyncClient`/`erly-rpc-tokio`.

### erly-fprof-tokio

**No findings.** Test surface is complete for this lifecycle-oriented BIF
wrapper:

- `tests/reply_unwrapping.rs` (15 tests): all ok / error paths for
  `trace_start`, `trace_stop`, `profile`, `profile_file`, `sample`,
  plus `NodeDown` and invalid-input early-exit paths.
- `tests/bootstrap_timeout.rs` (1 test): pins the gleader-bootstrap
  sub-millisecond timeout bound; uses `tokio::time::timeout` outer
  guard to prevent infinite hang on regression.
- `src/error.rs` (12 inline tests): per-variant display + From impls.
- DoD claims 15 + 1 + 12 tests. Actual counts match.
- No `#[ignore]`. ADR 0016 oracle carve-out correctly cited.

### erly-node-tokio

**Finding 2: Scope-doc test strategy does not mention `tests/pending_events_notify.rs`
or `tests/substrate.rs`.**

- **Code**: `crates/erly-node-tokio/tests/` contains 7 test files:
  `conformance.rs`, `mode_a.rs`, `mode_bc.rs`, `pending_events_notify.rs`,
  `realotp_exit_signals.rs`, `realotp_inbound_monitor.rs`, `substrate.rs`.
- **Scope doc test strategy** (`docs/crates/erly-node-tokio.md`, section
  "## Test strategy"): lists four bullet categories -- unit tests
  (`mode_a.rs`), mock-driven inter-node tests (`mode_bc.rs`),
  `NodeSubstrate` conformance (`conformance.rs`), and real-OTP
  integration tests (`realotp_exit_signals.rs` and
  `realotp_inbound_monitor.rs`). Neither `substrate.rs` (8 tests:
  `NodeSubstrate` surface drive against a real guard) nor
  `pending_events_notify.rs` (4 tests: `Node::pending_events_notified`
  `Notify` wakeup, lost-wakeup window, coalescing, pre-arm push
  semantics) are mentioned in the test strategy section.
- `substrate.rs` is mentioned in the DoD section ("Covered by `conformance.rs`"
  and "`substrate.rs` drives the full `NodeSubstrate` surface") but not
  in the separate test strategy section.
- `pending_events_notify.rs` is not mentioned anywhere in the scope doc.
  The API it tests (`Node::take_pending_events` + `Node::pending_events_notified`)
  is documented in the Scope section but the test file is omitted.
- **Severity**: drift (scope-doc test strategy section is incomplete; all
  tests are correctly written with proper self-skip or no OTP dependency;
  the gap is documentation-only).
- **Resolution**: Update the `## Test strategy` section to add two bullets:
  one for `substrate.rs` (drives the full `NodeSubstrate` surface --
  identity allocation, `spawn_local_named`, `send`, `reply_gen_call`,
  `reply_spawn_request` -- against a real guard) and one for
  `pending_events_notify.rs` (pins the `Node::pending_events_notified`
  wakeup, lost-wakeup-window, coalescing, and pre-arm-push semantics).

No other findings. All realotp tests use correct self-skip: inline
`epmd_available()`/`erl_available()` guards plus `OtpFixture::start`
returning `Some(f)`. No `#[ignore]`. `NodeSubstrate` conformance battery
present and correct. Cancellation-state-safety documented in the
Performance-budget section and enforced by the mutex-drop correctness
property.

### erly-app-runtime-tokio

**No findings.** Test surface is complete:

- `tests/reply_unwrapping.rs` (10 tests): happy-path per BIF, NodeDown,
  BadRpc, UnexpectedReply.
- `tests/realotp.rs` (1 test, multi-thread flavor): exercises all seven
  DoD verbs against a live OTP fixture. Self-skips via `OtpFixture::start`
  returning `Some(f) / None => return`. No `#[ignore]`.
- `src/error.rs` (8 inline tests).
- DoD claims a realotp test and a reply_unwrapping test: both present and
  match. ADR 0016 oracle carve-out correctly cited.

### erly-cprof-tokio

**No findings.** Standard tokio BIF-client stack:

- `tests/reply_unwrapping.rs` (16 tests): start/pause/stop/analyze/
  analyze_per_func reply paths, BadRpc, NodeDown, UnexpectedReply.
- `src/error.rs` (9 inline tests).
- Real-OTP integration deferred with explicit engineering reason (blocking
  sibling's realotp covers the same codec paths; no async-specific scenario
  has surfaced). No `#[ignore]`. ADR 0016 oracle carve-out correctly cited.
- DoD claims 25 tests (9 + 16). Actual counts: 9 + 16. Match.

### erly-supervisor-tokio

**No findings.** Standard tokio BIF-client stack:

- `tests/reply_unwrapping.rs` (22 tests): all eight BIF methods with
  happy-path drive-loop sanity per verb, `get_childspec` `{error, not_found}`
  -> `Ok(None)`, malformed-reply paths, per-destructive-verb
  `ChildMutationFailed`, BadRpc detection, NodeDown on adapter send error.
- `src/error.rs` (8 inline tests).
- Test-strategy section explicitly calls out "Test gap: real-BEAM async
  integration" and defers with an engineering reason -- consistent with
  the discipline of naming gaps explicitly rather than silently omitting
  them. No `#[ignore]`.
- Scope doc correctly notes cancellation-state-safety is inherited from
  `erly-rpc-tokio`'s contract rather than being tested per-method.
- DoD claims 22 + 8 tests. Actual counts match.

### erly-genserver-tokio

**No findings.** Thin async bridge over `erly-genserver-core`; test surface
is appropriate for a routing-only crate:

- `tests/callback_dispatch.rs` (14 tests): drives `AsyncGenServer`
  callback dispatch (call/cast/info/sys/kill routing, `terminate`
  lifecycle, init teardown, Killed-mailbox forwarding) via a real
  `erly-node-tokio::Node` with no OTP fixture.
- `tests/handle_node_event.rs` (3 tests): `PeerConnected` -> `handle_info({nodeup,})`,
  `PeerDisconnected` -> `handle_info({nodedown,})`, other events silently
  ignored.
- DoD claims "14 callback_dispatch tests + 3 handle_node_event tests".
  Actual counts: 14 + 3. Match.
- No `## Test strategy` section in the scope doc (only `## Definition of done`);
  the DoD adequately covers what ships. Structural omission but not a
  material gap since the DoD and code are in sync.
- No `#[ignore]`. ADR oracle posture correctly cites ADR 0036 (host-crate
  oracle carve-out -- no new wire decoding in this crate).

### erly-instrument-tokio

**No findings.** Standard tokio BIF-client stack:

- `tests/reply_unwrapping.rs` (10 tests): `allocations` and `carriers`
  success paths, BadRpc, NodeDown, UnexpectedReply.
- `src/error.rs` (11 inline tests): display + From impls.
- DoD claims "11 in src/error.rs, 10 in tests/reply_unwrapping.rs".
  Actual counts: 11 + 10. Match.
- No `#[ignore]`. Real-OTP integration deferred with engineering reason
  (blocking sibling's realotp covers the codec). ADR 0016 oracle
  carve-out correctly cited.

### erly-trace-tokio

**No findings.** Standard tokio BIF-client stack:

- `tests/reply_unwrapping.rs` (4 tests): tracer-setup control-plane
  reply shapes.
- `src/session.rs` inline (8 tests): trace/stop paths, BadRpc,
  RemoteRefused, UnexpectedReply, NodeDown.
- DoD claims "8 inline in session.rs, 4 in tests/reply_unwrapping.rs"
  = 12. Actual counts: 8 + 4. Match.
- No `#[ignore]`. Real-OTP integration deferred with engineering reason
  (TCP stream runs in `spawn_blocking`; blocking sibling's integration
  suite covers end-to-end). ADR 0016 oracle carve-out correctly cited.

### erly-system-info-tokio

**No findings.** Standard tokio BIF-client stack:

- `tests/reply_unwrapping.rs` (13 tests): per-BIF happy path,
  `schedulers_online` convenience wrapper, `system_info_many` empty-keys
  path, `nodes` non-list atom decode, NodeDown, BadRpc, UnexpectedReply.
- `src/error.rs` (10 inline tests): display + From impls.
- Scope doc test strategy correctly describes the reply-unwrapping surface
  and inline error tests.
- No `#[ignore]`. Real-OTP integration not claimed and not deferred
  (scope doc is silent, matching the rest of the BIF-client tokio family
  where no async-specific OTP scenario has surfaced). ADR 0016 oracle
  carve-out correctly cited.

## Summary

| Severity | Count |
|----------|-------|
| Blocker  | 0     |
| Drift    | 2     |
| Cosmetic | 0     |

**Drift finding 1**: `erly-eprof-tokio` -- `EprofScope::AllProcesses`
two-step wire expansion path (`encode_erlang_processes_call` +
`encode_start_profiling_pids_call`) is not covered by any test in the
async client. The gap propagated from the blocking sibling (batch 1
Finding 1, still open). The scope doc does not overclaim coverage, but the
path exists in production code and is exercised nowhere in the tokio tier.

**Drift finding 2**: `erly-node-tokio` -- scope-doc test strategy section
omits two test files: `tests/substrate.rs` (8 tests, full `NodeSubstrate`
surface drive) and `tests/pending_events_notify.rs` (4 tests, `Notify`
wakeup / lost-wakeup-window / coalescing / pre-arm-push). Both are correctly
implemented; the gap is documentation-only.

## Cross-cutting patterns observed

**Strong positives (tokio-tier norms well established):**

- `#[ignore]` is absent from all 12 crates. The self-skip discipline
  (`OtpFixture::start` returning `None => return`, or inline
  `epmd_available()`/`erl_available()` guards) is correct in every
  realotp test in the batch.
- `MockAsyncAdapter` (from `erly-otp-harness` behind `mock-tokio` feature)
  is used uniformly for mock tests across all BIF-client tokio crates. No
  per-crate `RecordingAdapter` clones found.
- Deferred realotp tests are consistently documented with explicit
  engineering reasons ("blocking sibling's realotp covers the same codec
  paths; no async-specific OTP scenario has surfaced"). The deferred
  language is terse and testable (a named trigger would remove the
  deferral).
- DoD test counts match actuals across all 12 crates. No overclaim of the
  kind found in batch 1 (`erly-eprof-blocking` AllProcesses DoD).
- ADR 0016 oracle carve-out is uniformly and correctly cited for all
  adapter-tier crates in the batch.
- Cancellation-state-safety is handled appropriately per crate tier:
  `erly-cluster-tokio` (complex drive loop with its own Mutex) has a
  dedicated cancellation-safety test; BIF-client tokio crates (cover,
  eprof, fprof, cprof, supervisor, instrument, trace, system-info)
  correctly document inheritance from `erly-rpc-tokio`'s contract without
  adding per-method tests, consistent with the stewardship doc's intent.

**Template-propagation risk (confirmed):**

- The `AllProcesses` gap in `erly-eprof-blocking` (batch 1 Finding 1)
  propagated to `erly-eprof-tokio` as expected. Both crate buildouts use
  the same encoder functions from `erly-eprof`; neither adds a test for
  the two-step expansion. The fix should land in both crates together.

**Scope-doc maintenance gap (pattern continues from batch 2):**

- Both drift findings in this batch are scope-doc text lagging
  implementation -- same class as all four batch-2 findings. The pattern
  is: test files were added or test files were never added to the strategy
  section when first written. No missing coverage; only documentation.
