# Test-discipline sweep -- axis-3 batch 9, 2026-06

Twelve-crate slice: the NodeSubstrate seam crate and its conformance
battery, the cluster-blocking client, the cluster discovery strategy,
the supervisor host bridges (blocking + tokio), the erpc host bridges
(blocking + tokio), the tokio dist pool and its shared types crate, the
app-runtime sans-io codec, and the code-server-model logic crate.
Continues from batches 1-8.

## Slice

erly-node-substrate, erly-node-substrate-conformance,
erly-cluster-blocking, erly-cluster-strategy,
erly-supervisor-host-blocking, erly-supervisor-host-tokio,
erly-erpc-host-blocking, erly-erpc-host-tokio,
erly-dist-pool-tokio, erly-dist-pool-types,
erly-app-runtime, erly-code-server-model.

## Methodology

Same as batches 1-8:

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

### erly-node-substrate

**Finding 1: Test strategy does not mention 5 inline tests in
`src/value_types.rs` that exercise the `decode_gen_call_tag` path.**

- **Test strategy** (`docs/crates/erly-node-substrate.md`, lines
  438-461): two bullets (conformance battery via
  `erly-node-substrate-conformance`, compile-time doc-test guard).
  No mention of inline tests in `src/value_types.rs`.
- **Code**: `src/value_types.rs` contains a `#[cfg(test)]` module (line
  183) with 5 `#[test]` functions: `decode_bare_mref_tag` (a plain
  `{alias, Ref}` 2-tuple tag), `decode_alias_cons_cell_tag` (an alias
  cons-cell tag `[Ref | tag_atom]`), `non_gen_call_atom_returns_none`
  (a random atom is not a tag), `wrong_arity_tuple_returns_none` (a
  non-2-tuple is not a tag), `improper_list_wrong_head_returns_none`
  (an improper list with a wrong head is not a tag).
- **Significance**: `decode_gen_call_tag` is called by
  `GenCallEnvelope::try_from_term` which every substrate host that
  handles `$gen_call` invokes; the two alias forms (mref tag and cons-
  cell tag) are the two distinct OTP encoding shapes. The inline tests
  are the load-bearing coverage for that decode path; they are absent
  from the test strategy entirely.
- **Severity**: drift (5 inline tests for a decode function central to
  the gen_call path are unlocated in the test strategy; a reader
  auditing the gen_call decode coverage cannot find them via the
  scope doc).
- **Resolution**: Add a test strategy bullet: "Inline `decode_gen_call_tag`
  tests (`src/value_types.rs`, 5 tests): `GenCallTag` bare mref and
  alias cons-cell encoding shapes; non-matching atom, wrong-arity
  tuple, and improper-list rejection."

No `#[ignore]`. Oracle posture (ADR 0008 N/A for a trait crate)
correctly documented. No fabricated stubs.

### erly-node-substrate-conformance

**No findings.** Test strategy names both test files and describes their
roles accurately:

- `tests/stub_conformance.rs` (1 test): runs `run_identity` against
  `StubSubstrate`.
- `tests/cross_substrate.rs` (2 tests): drives `EchoHost` over both the
  real `Node` and the stub.
- Oracle posture correctly documented (no ADR 0008 oracle; this crate
  IS the behavioural differential). No `#[ignore]`. No fabricated stubs.

### erly-cluster-blocking

**No findings.** Test strategy names `tests/lifecycle.rs` (15 tests) and
`tests/realotp.rs` (2 tests) with accurate content descriptions.
ADR 0016 oracle carve-out correctly stated. Self-skip discipline correct
in `tests/realotp.rs` (OtpFixture discipline; no `#[ignore]`). No inline
tests in src. No fabricated stubs.

### erly-cluster-strategy

**No findings.** Test strategy names all four per-strategy inline
modules (`src/static_strategy.rs`, `src/epmd_local.rs`, `src/dns.rs`,
`src/combined.rs`) and all three external test files (`tests/unit.rs`,
`tests/realepmd.rs`, `tests/realdns.rs`) with accurate content
descriptions. Oracle posture (ADR 0008 N/A) correctly documented and
explained. Self-skip discipline: `tests/realepmd.rs` uses an
`epmd_available()` probe; `tests/realdns.rs` uses the stable
`localhost` resolution path which does not require self-skipping. No
`#[ignore]`. No fabricated stubs.

### erly-supervisor-host-blocking

**No findings.** Test coverage section names `tests/strategies.rs`
(37 tests) and `tests/events.rs` (14 tests) and describes them by
content bullets. No inline tests in src. ADR 0036 oracle carve-out
(thin bridge over `erly-supervisor-host-core`) not explicitly cited but
the doc correctly notes "Substrate-generic state-machine coverage lives
in `erly-supervisor-host-core/tests/cross_substrate.rs`." No `#[ignore]`.
No fabricated stubs.

### erly-supervisor-host-tokio

**Finding 2: Test coverage section enumerates 15 test function bullets
but `tests/strategies.rs` ships 16 tests; `killed_during_one_for_all_
group_restart_drains_cleanly` is absent from the documentation.**

- **Test coverage** (`docs/crates/erly-supervisor-host-tokio.md`, lines
  283-319): 15 named test bullets, each corresponding to a tokio test
  function.
- **Actual file**: `crates/erly-supervisor-host-tokio/tests/strategies.rs`
  has 16 `#[tokio::test]` functions. The 16th is
  `killed_during_one_for_all_group_restart_drains_cleanly` (line 382).
  This test drives a `OneForAll` supervisor through a `MailboxEvent::
  Killed` that arrives while a group restart is already in flight --
  the edge case where the Killed-vs-Exit intercept runs mid-drain
  rather than on a quiescent mailbox. It is a distinct scenario from
  `killed_event_intercepted_not_routed_as_exit` (which tests the
  simple case with no in-flight restart).
- **Significance**: The test pins the intercept behaviour under
  OneForAll group-restart concurrency -- not covered by any other
  bullet and not exercised by the blocking bridge's conformance suite.
  Its absence from the documentation leaves the Killed-mid-restart
  coverage invisible.
- **Severity**: drift (one tokio test absent from the coverage section;
  the scenario is an OTP-correctness edge case, not a duplicate of an
  existing bullet).
- **Resolution**: Add a bullet: "`killed_during_one_for_all_group_restart_
  drains_cleanly` -- a `MailboxEvent::Killed` arriving while a
  `OneForAll` group restart is in progress drains cleanly; returns
  `Err(SupervisorTerminated { reason })` after completing the
  in-flight drain."

No `#[ignore]`. No fabricated stubs.

### erly-erpc-host-blocking

**Finding 3: Test coverage section does not mention 5 inline tests in
`src/host.rs` that exercise the `decode_erpc_call` private function.**

- **Test coverage** (`docs/crates/erly-erpc-host-blocking.md`, lines
  278-312): names `tests/dispatch.rs` (9 tests) and `tests/realotp.rs`
  (1 test). No mention of `src/host.rs`.
- **Code**: `crates/erly-erpc-host-blocking/src/host.rs` has a
  `#[cfg(test)]` module with 5 `#[test]` functions:
  `non_erpc_mfa_refuses_with_system_limit` (a non-erpc MFA returns
  `RefusedReason::WrongMfa`), `valid_erpc_request_decodes_ok`,
  `arg_list_wrong_length_refuses_with_argument_list_decode_failure`,
  `non_list_args_refuses_with_argument_list_decode_failure`,
  `non_ref_first_element_refuses_with_argument_list_decode_failure`.
  These test `decode_erpc_call` -- the private decoder that validates
  the `[Ref, M, F, ArgList]` argument structure of an incoming
  `SPAWN_REQUEST`. They are not covered by `tests/dispatch.rs` (which
  drives `handle_event` against the stub, not the decode internals
  directly).
- **Severity**: drift (5 inline tests for the erpc argument-decode path
  are absent from both the test strategy and test coverage sections;
  a reader checking decode-error coverage from the scope doc would find
  only the dispatch-level tests).
- **Resolution**: Add a "Inline decoder tests (`src/host.rs`, 5 tests)"
  bullet to the Test coverage section, naming the five functions and
  noting they test `decode_erpc_call` directly (distinct from the
  dispatch-level coverage in `tests/dispatch.rs`).

No `#[ignore]`. ADR 0036 "Owns" oracle posture correctly stated.
Self-skip discipline correct in `tests/realotp.rs`. No fabricated stubs.

### erly-erpc-host-tokio

**Finding 4: Test strategy and DoD both say "8 unit tests" in
`tests/dispatch.rs` but the file ships 9 tests.**

- **Test strategy** (`docs/crates/erly-erpc-host-tokio.md`, lines
  148-149): "`tests/dispatch.rs` -- 8 unit tests over the foreign
  `StubSubstrate`."
- **DoD** (line 122): "8 unit tests in `tests/dispatch.rs`."
- **Actual**: `crates/erly-erpc-host-tokio/tests/dispatch.rs` has 9
  `#[tokio::test]` functions. The 9th is
  `custom_reply_channel_capacity_accepts_and_drains` -- it tests
  `ErpcHost::build_with_reply_channel_capacity` (a separately declared
  public constructor) end-to-end: accepts an erpc request, dispatches
  the handler, drains the result. This test is listed in the Test
  coverage description (line 229) but the count in both the strategy
  and DoD was not updated when the test was added.
- **Severity**: drift (count mismatch between the two load-bearing count
  claims -- strategy and DoD both say 8 -- and reality; the Test
  coverage description correctly enumerates all 9).
- **Resolution**: Change "8 unit tests" to "9 unit tests" in both the
  Test strategy (line 148) and the DoD (line 122).

**Finding 5: Test strategy and test coverage sections do not mention 8
inline tests in `src/host.rs`.**

- **Scope doc**: neither the Test strategy (lines 135-151) nor the Test
  coverage section (lines 212-236) mentions `src/host.rs`.
- **Code**: `crates/erly-erpc-host-tokio/src/host.rs` has a
  `#[cfg(test)]` module with 8 `#[test]` functions:
  `build_error_term_has_one_frame_stack_with_called_mfa`,
  `build_panic_term_has_one_frame_stack_with_called_mfa`,
  `build_error_term_frame_carries_args`,
  `non_erpc_mfa_refuses_with_system_limit`,
  `valid_erpc_request_decodes_ok`,
  `arg_list_wrong_length_refuses_with_argument_list_decode_failure`,
  `non_list_args_refuses_with_argument_list_decode_failure`,
  `non_ref_first_element_refuses_with_argument_list_decode_failure`.
  The first three test `build_error_term` and `build_panic_term` (the
  exit-reason term builders that construct the `{Ref, error | throw,
  Reason, Stack}` shape); the remaining five mirror the blocking
  sibling's inline decode tests. Together they cover the term-building
  correctness path that `tests/dispatch.rs` exercises only end-to-end.
- **Severity**: drift (8 inline tests for the term-building and
  argument-decode paths are absent from both the test strategy and test
  coverage sections; same pattern as Finding 3 in the blocking sibling,
  but this crate additionally tests `build_panic_term` correctness
  inline).
- **Resolution**: Add an "Inline term-builder and decoder tests
  (`src/host.rs`, 8 tests)" bullet to the Test coverage section.

No `#[ignore]`. ADR 0036 "Owns" posture correctly stated. Self-skip
discipline correct. No fabricated stubs.

### erly-dist-pool-tokio

No findings. Crate Status is "in progress (Wave 3 of the concurrency
buildout)"; test strategy describes test categories without naming
files or counts, which is appropriate for an in-progress crate. Actual
test surface: `tests/pool.rs` (24 `#[tokio::test]` functions spanning
both `TaskPerPeer` and `Multiplexed` layouts via `both_layouts!` macro)
and 4 inline tests across `src/actor.rs` and `src/pool.rs`.
No `#[ignore]`. No fabricated stubs.

### erly-dist-pool-types

**Finding 6 (BLOCKER): Status is `ready (v0.1)` but all DoD checkboxes
are unchecked and the sole test-strategy obligation is unmet.**

- **Status header** (`docs/crates/erly-dist-pool-types.md`, line 1):
  `Status: ready (v0.1)`.
- **DoD** (lines 84-92): five checkboxes -- `just preflight` passes,
  layer 4 in xtask layer_map, both pool crates depend on it and
  re-export its types, type shape matches the dist-pool scope docs
  verbatim, no runtime dep -- all marked `[ ]` (unchecked).
- **Test strategy** (lines 98-103): "Round-trip serde tests if the
  types gain serde impls (deferred until a consumer needs them).
  Pattern-exhaustiveness lint tests on the `#[non_exhaustive]` enums."
  The `#[non_exhaustive]` claim is additionally wrong: none of the
  public enums (`ReconnectPolicy`, `PoolEvent`, `PeerDownReason`,
  `PeerState`, `FanOutError`, `SkipReason`, `PoolError`) carry the
  `#[non_exhaustive]` attribute in the shipped code. The enums are
  exhaustive; the strategy promises tests for a guard that does not
  exist.
- **Severity**: BLOCKER. ADR 0005 mandates the release-readiness
  checklist walk for every release. A crate with unchecked DoD items
  and a test strategy that references a non-existent attribute cannot
  be in `ready` status. The mismatch between the status field and the
  DoD is the primary blocker; the phantom `#[non_exhaustive]` promise
  in the strategy is the secondary issue.
- **Resolution**: (1) Do not bump Status to `ready` until all DoD
  checkboxes are verified and checked. (2) Remove or revise the
  "Pattern-exhaustiveness lint tests on the `#[non_exhaustive]` enums"
  line; as shipped no enums carry `#[non_exhaustive]`. If enums are
  intentionally exhaustive, the test-strategy line should either be
  removed or replaced with a note explaining why `#[non_exhaustive]`
  was not applied.

No `#[ignore]`. No inline or external test files (zero tests shipped).

### erly-app-runtime

**Finding 7: Test strategy does not mention 24 inline tests across
three source files.**

- **Test strategy** (`docs/crates/erly-app-runtime.md`, lines 389-432):
  names four external test files (`tests/decoding.rs`,
  `tests/encoding.rs`, `tests/oracle.rs`, `tests/proptest_round_trip.rs`)
  and their counts or descriptions. No mention of inline tests in any
  source file.
- **Actual inline tests**:
  - `src/decoding.rs` (13 tests): per-`parse_*_reply` function unit
    tests, including the `None`-from-`undefined` return and
    `Option<Option<T>>` shape for `mod_callback` / `start_phases`.
  - `src/error.rs` (7 tests): per-`AppRuntimeError` variant construction
    and `Display` / `From` impl coverage.
  - `src/types.rs` (4 tests): `ApplicationKey` variant accessor tests;
    `AppKeys` field-presence round-trips.
  - Total: 24 inline tests.
- **Significance**: The inline tests in `src/decoding.rs` are the most
  specific unit-level coverage for the parse functions the oracle tests
  exercise end-to-end; they include boundary cases (the `None`-from-
  `undefined` path in `parse_get_application_reply`) that the oracle
  fixtures do not exercise in isolation.
- **Severity**: drift (24 inline tests absent from test strategy; the
  pattern is the same as Findings 1, 3, 5 above and matches the
  dominant cross-batch drift shape).
- **Resolution**: Extend the test strategy with per-source-file bullets:
  "Inline decoder tests (`src/decoding.rs`, 13 tests): per-BIF unit
  cases including `None`-from-`undefined` paths. Inline error tests
  (`src/error.rs`, 7 tests): per-variant `Display` / `From` coverage.
  Inline type tests (`src/types.rs`, 4 tests): `ApplicationKey` and
  `AppKeys` accessor correctness."

No `#[ignore]`. Oracle discipline correct (1 oracle test, 14 oracle
scenarios). Property-test discipline correct (8 proptest cases). No
fabricated stubs.

### erly-code-server-model

**Finding 8: Test strategy does not name test files or counts; the
`tests/otp_fidelity.rs` file (9 proptest cases) is entirely absent.**

- **Test strategy** (`docs/crates/erly-code-server-model.md`, lines
  502-526): four bullets (unit tests, property tests, no oracle, no
  fuzz) with no file names or counts.
- **Actual test files**:
  - `tests/unit.rs` (51 tests): per-outcome-variant transition tests,
    each asserting a hand-constructed `(snapshot, outcome)` pair.
  - `tests/proptest.rs` (2 `proptest!` blocks): structural invariants
    (two-version, holders-without-old, `validate()` clean,
    auto-purge killed set) over arbitrary `Snapshot` shapes.
  - `tests/otp_fidelity.rs` (9 `proptest!` blocks): OTP post-condition
    fidelity tests. These encode the actual OTP post-conditions from
    `beam_bif_load.c` and `code_server.erl` (the `not_purged` guard at
    line 446, the `beam_make_current_old` skip at lines 2468-2475, the
    `erts_finish_loading` write-curr-only at line 307, the
    `do_finish_loading` atomic-load pass) as checkable proptest
    invariants. They are explicitly separated from the structural
    proptest.rs because their failure mode is "OTP semantics wrong,"
    not "snapshot shape invalid." This file is absent from the test
    strategy entirely.
  - `src/error.rs` (1 inline test): `Display` format for one error variant.
- **Severity**: drift (the `tests/otp_fidelity.rs` omission is the most
  significant gap: 9 proptest cases encoding direct OTP source citations
  are not mentioned; a reader auditing OTP-fidelity coverage cannot find
  the file via the scope doc; the distinction between structural and
  OTP-post-condition proptests is load-bearing for understanding what
  the tests actually claim).
- **Resolution**: Extend the test strategy with per-file bullets: "Per-
  outcome unit tests (`tests/unit.rs`, 51 tests). Structural invariant
  proptests (`tests/proptest.rs`, 2 cases): two-version / holders-
  without-old / validate-clean / auto-purge-killed invariants. OTP
  post-condition fidelity proptests (`tests/otp_fidelity.rs`, 9 cases):
  post-conditions from `beam_bif_load.c` and `code_server.erl` encoded
  as checkable invariants. Inline error tests (`src/error.rs`, 1 test)."

**Finding 9: "No oracle" justification cites ADR 0010 (view-crate
oracle-inheritance criterion) but this crate is not a view crate.**

- **Test strategy** (lines 515-522): "No oracle. Per ADR 0010 (view-
  crate inheritance criterion), this is a *logic* crate, not a format /
  protocol decoder."
- **ADR 0010** (0010-view-crate-oracle-inheritance.md) applies to
  "view crates" whose inputs are already-decoded values from upstream
  format crates (`Vec<Form>` from `erly-erl-ast`, `ParsedBeam` from
  `erly-beam-format`, etc.) and whose job is structural selection over
  those values. `erly-code-server-model` has no upstream format crate;
  it models the OTP code-server state machine from first principles with
  a `Snapshot` type it defines itself. It is a logic/state-machine
  crate, not a view crate.
- The reasoning is sound ("there is no OTP format to differential test
  against; `code_server.erl` is a live process") but the cited ADR does
  not apply and the text could mislead future authors into thinking
  logic crates are covered by the view-crate criterion.
- **Severity**: drift (wrong ADR citation; matches the template-copy ADR-
  citation drift pitfall in CLAUDE.md).
- **Resolution**: Replace "Per ADR 0010" with a direct rationale: "This
  crate models the code-server state machine from first principles;
  there is no format or protocol byte surface to differential test
  against, and `code_server.erl` is a live process whose rules this
  crate encodes from source reading rather than from captured bytes.
  ADR 0008 does not apply."

No `#[ignore]`. No fabricated stubs.

## Cross-crate pattern: inline tests absent from test strategy

Findings 1, 3, 5, 7 repeat the dominant pattern from batches 2-8: inline
tests in `src/*.rs` files are absent from the crate's scope-doc test
strategy. The same drift propagates via scope-doc templates: the template
names external test files (or omits them, per batch 7-8's probe.rs gap)
but never includes a dedicated inline-test bullet. Crates affected in
this batch: erly-node-substrate (`src/value_types.rs`, 5 tests),
erly-erpc-host-blocking (`src/host.rs`, 5 tests), erly-erpc-host-tokio
(`src/host.rs`, 8 tests), erly-app-runtime (`src/decoding.rs`,
`src/error.rs`, `src/types.rs`, 24 tests total). The fix is the same in
each: add per-source-file bullets naming the inline test module and its
count.

## Summary

| Severity | Count |
|----------|-------|
| Blocker  | 1     |
| Drift    | 8     |
| Cosmetic | 0     |

**BLOCKER:**

1. `erly-dist-pool-types` -- Status claims `ready (v0.1)` but all five
   DoD checkboxes are unchecked `[ ]` and the test strategy promises
   "Pattern-exhaustiveness lint tests on the `#[non_exhaustive]` enums"
   for attributes that do not exist in the shipped code. Zero tests
   ship. ADR 0005 requires the readiness checklist walk before any
   release; it was not done.

**Drift findings:**

1. `erly-node-substrate` -- 5 inline tests in `src/value_types.rs` for
   the `decode_gen_call_tag` gen_call decode path absent from the test
   strategy.

2. `erly-supervisor-host-tokio` -- test coverage section lists 15 test
   bullets but `tests/strategies.rs` ships 16 tests; the missing test
   is `killed_during_one_for_all_group_restart_drains_cleanly` (Killed
   intercept during an active OneForAll group restart).

3. `erly-erpc-host-blocking` -- test coverage does not mention 5 inline
   tests in `src/host.rs` that test `decode_erpc_call` directly.

4. `erly-erpc-host-tokio` -- Test strategy and DoD claim "8 unit tests"
   in `tests/dispatch.rs` but the file ships 9; the 9th test
   (`custom_reply_channel_capacity_accepts_and_drains`) is missing from
   both counts.

5. `erly-erpc-host-tokio` -- 8 inline tests in `src/host.rs` (term-
   builder and decoder paths) absent from both the test strategy and
   test coverage sections.

6. `erly-app-runtime` -- 24 inline tests across `src/decoding.rs`,
   `src/error.rs`, `src/types.rs` absent from the test strategy.

7. `erly-code-server-model` -- `tests/otp_fidelity.rs` (9 proptest
   cases for OTP post-conditions) absent from the test strategy; no
   file names or counts given for any test file.

8. `erly-code-server-model` -- "No oracle" justification cites ADR 0010
   (view-crate oracle-inheritance criterion) but this crate is not a
   view crate; the reasoning is sound but the citation is wrong.

**Four clean crates:**

- `erly-node-substrate-conformance` -- test strategy names both files
  accurately.
- `erly-cluster-blocking` -- test strategy names lifecycle.rs and
  realotp.rs with accurate descriptions; all discipline correct.
- `erly-cluster-strategy` -- test strategy names all inline modules and
  external test files with accurate descriptions; all discipline correct.
- `erly-supervisor-host-blocking` -- test coverage names strategies.rs
  and events.rs with content bullets; all discipline correct.

## Cross-cutting observations

**Strong positives:**

- No `#[ignore]` attributes in any crate in this slice. Self-skip
  discipline is uniformly correct throughout: erpc-host-blocking /
  erpc-host-tokio / cluster-blocking / cluster-strategy use OtpFixture
  or availability-probe self-skip for live tests.
- Oracle discipline is correct: erpc-host-blocking and erpc-host-tokio
  correctly hold the ADR 0036 "Owns" posture (the live OTP differential
  is the oracle); cluster-blocking correctly holds the ADR 0016 adapter
  carve-out. No format/protocol crates without oracles.
- No fabricated stub returns in any crate.
- supervisor-host-blocking and supervisor-host-tokio both correctly
  note the substrate-generic state-machine coverage delegation to
  `erly-supervisor-host-core/tests/cross_substrate.rs`.

**Scope-doc maintenance gap (pattern continues from batches 2-8):**

The dominant shape is inline tests absent from test strategies (Findings
1, 3, 5, 7). This is the same "template does not include a dedicated
inline-test bullet" root cause as prior batches. Three of the four
affected crates in this batch (node-substrate, erpc-host-blocking,
erpc-host-tokio) also share the same template-driven omission for their
`src/host.rs` / `src/value_types.rs` decode/decode-helper tests.

The `erly-dist-pool-types` BLOCKER is a distinct pattern: Status was
flipped to `ready` without walking the DoD checklist and without
delivering on the test strategy's only concrete commitment. A crate that
is "types-only" with no tests is fine when in-progress; it is not fine
when marked ready.
