# Test-discipline sweep -- axis-3 batch 1, 2026-06

Twelve-crate slice. First axis-3 pass; no prior axis-3 findings to
compare against.

## Methodology

For each crate:

1. Listed all test files (`find crates/<name>/tests -name "*.rs"`) and
   source files containing `#[cfg(test)]` blocks.
2. Scanned for `#[ignore]` attributes -- both bare and annotated.
3. Checked self-skip discipline: realotp / live tests should use
   `OtpFixture::start` returning `None` (or the erldist-blocking
   inline availability probe), not `#[ignore]`.
4. Verified round-trip property tests exist for encode/decode pairs.
5. Verified oracle coverage (ADR 0008) for format/protocol crates.
6. Checked for fabricated stub returns (mock helpers returning empty
   vecs or `Default::default()` where real shapes are expected).
7. Verified scope-doc DoD test-coverage claims match what actually
   ships in the test files.
8. Spot-checked lifecycle and wire-encoding tests for coverage gaps.

Crates with no `tests/` directory at all were not in this slice. The
`cargo xtask check-badrpc` gate was consulted for the BIF-codec crates
to confirm the `is_badrpc` discipline; the gate is mechanized and
green across the workspace.

## Findings

### erly-etf

**No findings.** Test suite is exemplary:

- `tests/decode_realfixture.rs`: real fixture (Dbgi from
  `test_simple.beam`, compressed ETF, OTP 27).
- `tests/etf_oracle.rs`: differential oracle, round-trip
  decode+re-encode == OTP bytes.
- `tests/roundtrip.rs`: proptest round-trip covering all Term
  variants including Pid/Port/Ref creation=0 (ADR 0012).
- `tests/decode_unit.rs`: per-variant unit coverage.
- `tests/probe.rs` and `tests/serde_roundtrip.rs`: additional
  functional coverage.
- No `#[ignore]`. Fuzz target deferred with an explicit engineering
  reason (harness infra not in workspace yet) -- correctly stated
  in scope doc's Deferred section.

### erly-node-blocking

**No findings.** Comprehensive test suite:

- `tests/realotp.rs`: self-skip via `match OtpFixture::start { None
  => return, ... }` -- correct pattern, no `#[ignore]`.
- `tests/realotp_tls_inbound.rs`: TLS inbound path, same self-skip.
- `tests/conformance.rs`: cross-substrate conformance battery against
  the `NodeSubstrate` spec.
- `tests/unit.rs`: identity allocation, mailbox, peer-registry
  invariants.
- `tests/substrate.rs`: substrate-event wiring.
- No fabricated stubs.

### erly-erldist-blocking

**No findings.** Test suite is appropriate to the adapter tier:

- `tests/realotp.rs`: inline availability probe (`epmd_available()` /
  `erl_available()`), not `#[ignore]`. Two scenarios:
  `connect_and_rpc_call_returns_node_name` and
  `connect_with_dynamic_name_gets_acceptor_assigned_name`.
- `tests/unit.rs`: in-process scripted-dist harness covering
  handshake paths, tick config, error variants.
- `tests/waker.rs`: waker delivery under backpressure.
- Round-trip property tests deferred to `erly-erldist` (sans-io
  codec); correctly documented in scope doc with an engineering
  reason.
- ADR 0016 adapter-crate carve-out correctly cited: no oracle file.

### erly-supervisor-blocking

**No findings.** Standard phase-9.5 BIF-client test stack:

- `tests/realotp.rs`: `OtpFixture::start` self-skip, exercises all
  DoD verbs against `kernel_sup` (always present, no custom module).
- `tests/lifecycle.rs`: `MockAdapter` lifecycle sequencing;
  `channel_close_after_send` -> `NodeDown`; `failing` adapter ->
  `Adapter`; decode-error-recovery.
- `tests/reply_unwrapping.rs`: happy-path + error envelope shapes.
- No `#[ignore]`.

### erly-cluster-mutate

**No findings.** Inline unit tests (56 `#[test]` across source
modules) plus:

- `tests/session.rs`: `MutateSession` against `MockAdapter`, smoke
  path per submodule + full `SessionError` variant coverage.
- `tests/realotp.rs`: `OtpFixture::start` self-skip, mutate + read
  pairing for every v0.1 verb.
- No `#[ignore]`. No oracle file; correctly deferred to
  `erly-rpc`/`erly-erldist` via ADR 0016.

### erly-eprof-blocking

**Finding 1: `EprofScope::AllProcesses` encode path has no wire test
-- DoD overclaims coverage.**

- **Scope doc DoD** (`docs/crates/erly-eprof-blocking.md`, line 356)
  claims: `tests/wire_encoding.rs` covers `start_profiling
  Empty/Named-single/Named-multiple/AllProcesses`.
- **Code**: `tests/wire_encoding.rs` covers `Empty`, `Named-single`,
  `Named-multiple`, and `Pids`, but has no test for `AllProcesses`.
  The `AllProcesses` path in `client.rs` calls two wire functions --
  `encode_erlang_processes_call()` and
  `encode_start_profiling_pids_call()` -- both exported via
  `_internals` but neither has a dedicated wire-encoding test.
  `tests/lifecycle.rs` and `tests/realotp.rs` also contain no
  `AllProcesses` coverage.
- **Severity**: drift (DoD overclaim; the variant exists, compiles,
  and ships, but the golden argument-encoding test the DoD promises
  is absent).
- **Resolution**: Add two tests to `tests/wire_encoding.rs`:
  (1) `erlang_processes_encodes_no_args_call` -- asserts
  `encode_erlang_processes_call()` produces `module=erlang`,
  `function=processes`, `args=Nil`. (2) `start_profiling_all_processes_expands_to_pid_list_call`
  -- calls `encode_start_profiling_pids_call` with a small synthetic
  pid slice and asserts the module/function/args shape. Update the
  DoD line to match (or add a lifecycle test that exercises the
  `AllProcesses` branch via `MockAdapter` with two scripted replies:
  pid list then `profiling_started`). Also cross-check whether
  `erly-eprof-tokio` has the same gap.

No other findings in this crate. The realotp self-skip is correct;
`#[ignore]` was removed in an earlier wave and replaced with
`EprofPattern::module`-restricted patterns that complete within the
RPC budget.

### erly-fprof-blocking

**No findings.**

- `tests/wire_encoding.rs`: 15 tests covering all BIF encoder
  functions including charlist-encoding of filenames.
- `tests/lifecycle.rs`: mock-adapter sequencing.
- `tests/reply_unwrapping.rs`: envelope shapes and error variants.
- `tests/realotp.rs`: `OtpFixture::start` self-skip; `FprofProcs::New`
  variant chosen to keep trace volume near-zero (rationale documented
  in the test file header -- important, keeps the test deterministic
  on busy CI without a timeout fight).
- No `#[ignore]`.

### erly-cover-blocking

**No findings.** The richest test surface in this batch:

- `tests/unit.rs`: pure-Rust config and decoder tests, no I/O.
- `tests/lifecycle.rs`: mock-adapter sequencing for both native and
  form-patch paths; the fixture includes exact RPC orderings for
  `RequireAnchor` and `NoAnchor` paths.
- `tests/reply_unwrapping.rs`: envelope shapes.
- `tests/recipe.rs`: `between`/`watch` recipes including
  `catch_unwind` path for panic-during-measurement.
- `tests/realotp.rs`: 12 tests, self-skip via `OtpFixture::start` plus
  an Elixir matrix skip. Three-node cluster test lives separately in
  `tests/cluster_realotp.rs`.
- `tests/cluster_realotp.rs`: formerly `#[ignore]`-gated; header
  documents the fix that made them reliable (pool liveness probe
  before `Up` declaration).
- No current `#[ignore]`.

### erly-cluster

**No findings.**

- `tests/unit.rs`: 105 tests, per-submodule / per-verb / per-error-
  variant. 2136 lines. Header explicitly states "No I/O. No
  `#[ignore]`. These run in every `cargo test` invocation."
- `tests/session.rs`: `MockAdapter` smoke path and full `SessionError`
  variant coverage.
- `tests/realotp.rs`: `OtpFixture::start` self-skip. ADR 0016
  adapter-crate carve-out correctly cited.
- No fabricated stubs; reply terms are hand-constructed from OTP's
  documented wire shapes.

### erly-types

**No findings.** This crate is a type-lattice algebra with no OTP
wire protocol, so the normal oracle / real-fixture discipline does not
apply (correctly noted in the test headers with explicit ADR 0008 N/A
justification).

- `tests/lattice_proptest.rs`: 21 proptest properties covering all
  lattice laws (commutativity, associativity, absorption, De Morgan,
  double negation, etc.). Default 4096 cases with `ERLY_TYPES_PROPTEST_CASES`
  override for deep runs. Properly bounded to keep the suite under 5s.
- `tests/algebra.rs`, `tests/canonicalisation.rs`, `tests/widening.rs`,
  `tests/view.rs`, `tests/opaque_view.rs`: deterministic unit coverage
  for specific type combinations.
- No `#[ignore]`. No fabricated stubs.

### erly-app-runtime-blocking

**No findings.** Standard phase-9.5 BIF-client test stack:

- `tests/realotp.rs`: `OtpFixture::start` self-skip; exercises all DoD
  verbs (`which_applications`, `get_all_env`, `get_all_key`,
  `get_application`, `get_key`).
- `tests/lifecycle.rs`: mock-adapter sequencing (5-RPC sequence,
  drop-sends-nothing, decode-error-recovery).
- `tests/reply_unwrapping.rs`: `undefined` -> `None`, `{ok, Value}` ->
  `Some(...)`, loaded-applications charlist decode, three live-only
  error variants.
- No `#[ignore]`.

### erly-rpc

**No findings.** Oracle coverage is solid and the encode-direction
gap identified in the scope doc (Open Q5) is now closed:

- `tests/rpc_oracle.rs`: structural assertions (our envelope matches
  OTP's wire shape) plus `our_rpc_envelope_matches_otp_wire_bytes`
  (identity-canonicalised byte compare via `IdentityCanon`). The
  two identity-shape divergences (alias ref word count, group_leader
  vs self_pid) are explicitly documented with masking rationale.
- `tests/proptest_round_trip.rs`: reply-term preservation through
  call+reply matching; `ErpcReply::parse` structural decode.
- `tests/rpc_unit.rs`: per-shape encode, state-machine paths, alias-
  mref correlation, erpc reply handling.
- No `#[ignore]`.

## Summary

| Severity | Count |
|----------|-------|
| Blocker  | 0     |
| Drift    | 1     |
| Cosmetic | 0     |

**Drift finding**: `erly-eprof-blocking` -- `EprofScope::AllProcesses`
wire-encoding path (`encode_erlang_processes_call` +
`encode_start_profiling_pids_call`) is untested at the golden-argument
level; scope-doc DoD overclaims coverage of this variant.

## Cross-cutting patterns observed

**Strong positives (well-established norms):**

- Self-skip discipline is uniformly correct across all 12 crates. No
  `#[ignore]` attributes anywhere in the slice. Every realotp test
  uses `OtpFixture::start` returning `None => return` (or the inline
  availability probe in `erly-erldist-blocking` which sits below the
  harness).
- Mock tests use the shared `erly_otp_harness::mock::MockAdapter` per
  the canonical pitfall; no per-crate `RecordingAdapter` clones in
  this batch.
- BIF-codec crates uniformly have three test files: lifecycle
  (mock-adapter sequencing), reply_unwrapping (envelope shapes), and
  realotp (live differential). The pattern is consistent.
- `erly-cluster` inline unit tests (hand-constructed reply Terms per
  verb, per error variant) are thorough and well-documented.

**Template propagation risk (one instance):**

- The `AllProcesses` gap in `erly-eprof-blocking` should be checked
  in `erly-eprof-tokio` (its tokio sibling), which follows the same
  scope and wire.rs structure. If the wire_encoding tests were copied
  from a template at buildout time, the gap propagated.
