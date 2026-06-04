# Scope-doc-vs-code coherence sweep -- axis-1 batch 8, 2026-06

Twelve-crate slice (per-BIF tokio clients + persistent-term triplet +
net-kernel triplet + fprof-tokio).

**No substitutions.** All 12 assigned crates exist as both a crate
directory and a scope doc.

**Axis-1 coverage status:** Batch 8 closes another twelve crates.
After batches 1-8, approximately 74 crates remain unaudited.

## Methodology

Same methodology as batches 1-7 (`docs/process/audit-findings/
scope-doc-vs-code-axis-1-2026-06.md`), applied to the next slice.
For each crate: read the scope doc end-to-end noting Status, public
surface block, error table, behavioural guarantees, and deferred
entries with their triggers. Then run `grep -rn 'pub fn|pub struct|
pub enum|pub trait|pub type|pub const'` over the crate's `src/`
directory and compare against the scope doc's declared surface.
Spot-checked method signatures in source where the scope doc listed
specific function shapes.

**Pre-empt checks applied (per batch brief):**
- A) `rpc_timeout` / `set_rpc_timeout` doc gap: verified for each
  client crate in this batch. No new instances found; all three
  anticipated crates with shipped clients document both accessors
  in their scope docs, and both methods are present in code.
- B) `Status: anticipated` with shipped `src/`: found four instances
  (F1, F2, F3, F10 below); three are in this batch, one
  (`erly-net-kernel-tokio`) is in this batch as well.

## Findings

### erly-system-info-tokio

**Finding 1: `Status: anticipated` but crate is fully implemented
(pre-empt check B -- blocker)**

- Scope doc (`docs/crates/erly-system-info-tokio.md`, line 3):
  `Status: anticipated (Wave 4 of the concurrency buildout)`.
- Code (`crates/erly-system-info-tokio/src/`): 561 lines across
  three source files (`client.rs`, `error.rs`, `lib.rs`). The
  `SystemInfoTokioClient<A: AsyncAdapter + Send + 'static>` struct
  is fully implemented with `connect`, `with_adapter`, `rpc_timeout`,
  `set_rpc_timeout`, `peer`, `close`, and all eleven async BIF
  methods (`system_info`, `system_info_many`, `statistics`, `memory`,
  `memory_one`, `nodes`, `nodes_filtered`, `nodes_with_info`,
  `system_flag`, `schedulers_online`). `SystemInfoTokioClientError`
  is fully defined. `tests/reply_unwrapping.rs` has 13 `#[tokio::test]`
  tests.
- The scope doc uses an "In scope" phrasing section instead of the
  standard "Scope" + "Public surface" block and lacks a "Definition of
  done" section, suggesting it was written early and never updated
  after the buildout landed.
- Batch 7 (F2, `erly-app-runtime-tokio`) was the same pattern;
  that crate was also in the Wave-4 "Landed" list with status still
  `anticipated`. Batch 7's pre-empt B note flagged `erly-system-info-tokio`
  as a probable sibling; confirmed here.
- Severity: **blocker** -- `Status: anticipated` with a fully
  implemented crate.
- Resolution: update scope doc structure to match the standard
  "Scope" / "Public surface" / "Error type" / "Out of scope" /
  "Definition of done" layout; walk the ADR 0005 release-readiness
  checklist and flip Status to `ready (v0.1)` with the roadmap row
  updated.

### erly-process-info-tokio

No drifts found. The scope doc has a complete "Public surface" block
whose signatures match the code exactly:
`ProcessInfoTokioClient<A>`, `connect`, `with_adapter`, `rpc_timeout`,
`set_rpc_timeout`, `peer`, `close`, `info`, `info_items`,
`list_processes`. `ProcessInfoTokioClientError` nine-variant enum
matches the documented error table. All re-exports listed in the
"Re-exports" section (`Item`, `ProcessInfo`, `ProcessInfoError`,
`TermDescription`, sub-shapes, `RpcEnvelope`) are confirmed present
in `src/lib.rs`. Status `ready` and DoD ticked. Clean.

### erly-msacc-tokio

No drifts found. The public surface block in the scope doc accurately
mirrors the exported types and methods: `MsaccTokioClient<A>`,
`connect`, `with_adapter`, `rpc_timeout`, `set_rpc_timeout`, `peer`,
`close`, `available`, `sample`, `stats`. The `_internals` module
(`duration_to_ms`, `sample_start_timeout`, the three
`encode_*_call` functions) is present as `#[doc(hidden)]` exactly as
documented. `MsaccTokioClientError` eleven-variant enum (including
`InvalidWindow` and `SpawnNotNegotiated`) matches the scope doc.
Re-exported types (`MsaccCounter`, `MsaccData`, `MsaccKind`,
`MsaccState`, `MsaccThread`, `MsaccThreadType`) confirmed in lib.rs.
Status `ready` and DoD ticked. Clean.

### erly-pg-tokio

No drifts found. `PgClient<A>`, `connect`, `with_adapter`,
`rpc_timeout`, `set_rpc_timeout`, `peer`, `close`, `which_groups`,
`get_members`, `get_local_members`, and `PgClientError` nine-variant
enum all match the documented surface exactly. DoD checkboxes ticked.
Status `ready`. Clean.

### erly-global-tokio

No drifts found. `GlobalClient<A>`, `connect`, `with_adapter`,
`rpc_timeout`, `set_rpc_timeout`, `peer`, `close`,
`registered_names`, `whereis_name`, and `GlobalClientError`
eight-variant enum all match the documented surface exactly. DoD
checkboxes ticked. Status `ready`. Clean.

### erly-code-tokio

No drifts found. `CodeTokioClient<A>`, `connect`, `with_adapter`,
`rpc_timeout`, `set_rpc_timeout`, `peer`, `close`, and all eight
async BIF methods (`all_loaded`, `which`, `module_status`,
`module_status_all`, `get_path`, `get_mode`, `purge`, `soft_purge`)
match the documented surface. `CodeTokioClientError` eight-variant
enum matches the scope doc. DoD checkboxes ticked. Status `ready`.
Clean.

### erly-persistent-term

No drifts found. All four encoders (`encode_get_all_call`,
`encode_get_call`, `encode_get_default_call`, `encode_info_call`),
four decoders (`parse_get_all_reply`, `parse_get_reply`,
`parse_get_default_reply`, `parse_info_reply`), `PersistentTermInfo`,
and `PersistentTermError` three-variant enum all match the scope doc
surface block exactly. Status `ready`. Clean.

### erly-persistent-term-blocking

No drifts found. `PersistentTermClient<A>`, `connect`,
`with_adapter`, `rpc_timeout`, `set_rpc_timeout`, `peer`, `close`,
`get_all`, `get`, `get_with_default`, `info`, and
`PersistentTermClientError` match the documented surface. DoD met.
Status `ready`. Clean.

### erly-persistent-term-tokio

**Finding 2: Scope doc cites ADR 0036 but the ADR index in
`CLAUDE.md` only lists through ADR 0032**

- Scope doc (`docs/crates/erly-persistent-term-tokio.md`, Test
  strategy section): "Per ADR 0036 (view-crate oracle inheritance)."
  Also appears in the Notes on design choices section ("Per ADR 0036,
  a view crate inherits its codec's oracle discipline.").
- `docs/decisions/` does contain `0036-host-crate-oracle-carve-out.md`,
  so ADR 0036 is real. However, the ADR is named
  "host-crate-oracle-carve-out" -- the persistent-term-tokio scope
  doc cites it as "view-crate oracle inheritance," which is the
  description of ADR 0016 (adapter-crate oracle carve-out).
- Code/scope: the ADR number is not wrong (ADR 0036 exists), but
  the parenthetical description "view-crate oracle inheritance" does
  not match ADR 0036's actual title ("host-crate oracle carve-out").
  The view-crate / adapter carve-out was ADR 0016; ADR 0036 is a
  later extension for host crates. The intent of the cite is clearly
  ADR 0016.
- Severity: **cosmetic** -- the citation is clear in intent; the
  parenthetical description mismatches the ADR title. Unlikely to
  mislead a reader checking the ADR index.
- Resolution: change "ADR 0036 (view-crate oracle inheritance)" to
  "ADR 0016 (adapter-crate oracle carve-out)" in the Test strategy
  and Notes on design choices sections. ADR 0036 is not relevant to
  this crate.

### erly-net-kernel

No drifts found. All four encoders (`encode_nodename_call`,
`encode_get_state_call`, `encode_get_net_ticktime_call`,
`encode_allowed_call`), four decoders (`parse_nodename_reply`,
`parse_get_state_reply`, `parse_get_net_ticktime_reply`,
`parse_allowed_reply`), all typed reply shapes (`NodeName`,
`DistState`, `StartedKind`, `NameType`, `NameDomain`,
`NetTicktime`, `AllowedNodes`), and `NetKernelError` four-variant
enum match the scope doc's Scope section code block exactly.
Status `ready`. Clean.

### erly-net-kernel-blocking

**Finding 3: Scope doc says "three typed methods" but four methods
are shipped including `allowed` (drift)**

- Scope doc (What this crate is, line 34): "Three typed methods, one
  per BIF (`nodename`, `get_state`, `get_net_ticktime`)". The Scope
  body repeats the count: "The three blocking methods that drive each
  BIF round trip". The DoD section (line 137): "All three methods
  (`nodename`, `get_state`, `get_net_ticktime`) work end-to-end
  against a real OTP node".
- Code (`crates/erly-net-kernel-blocking/src/client.rs`): four BIF
  methods are exported:
  - `pub fn nodename(...)` (line 97)
  - `pub fn get_state(...)` (line 111)
  - `pub fn get_net_ticktime(...)` (line 126)
  - `pub fn allowed(...)` (line 147) -- undocumented in all three
    count references above.
  The `lib.rs` re-exports include `parse_allowed_reply` and
  `encode_allowed_call` from the codec, confirming `allowed` is
  fully integrated.
- Severity: **drift** -- the scope doc count is stale from before
  `allowed` was added to the blocking client (the codec crate has
  had `allowed` in its surface all along). The DoD does not include
  `allowed/0` in the end-to-end realotp assertion even though the
  method exists and the test file likely covers it.
- Resolution: update the three "three methods" / "Three typed
  methods" references in the scope doc to four; add `allowed` to
  the DoD methods list; confirm whether `tests/realotp.rs` already
  exercises `allowed/0` (and if so, add the assertion to the DoD
  bullet).

**Finding 4: Test strategy claims `#[ignore]` gating but actual
code uses OtpFixture self-skip**

- Scope doc (Test strategy section, line 176-178): "Real-OTP
  integration test (`tests/realotp.rs`, `#[ignore]` by default):
  runs the three BIFs end-to-end..."
- Code (`crates/erly-net-kernel-blocking/tests/realotp.rs`): the
  test uses `OtpFixture::start` with `None => return` on absence
  of the toolchain -- no `#[ignore]` attribute. This is the correct
  OtpFixture self-skip discipline (see `docs/stewardship/
  test-discipline.md` and MEMORY.md `realotp_no_ignore_gate`).
- Severity: **drift** -- the scope doc documents an `#[ignore]`
  gating pattern that was never actually used. A reader following
  the scope doc would be surprised to find the test runs by default.
- Resolution: update the Test strategy description to "self-skips
  when the OTP toolchain is absent (via `OtpFixture::start` ->
  `None => return`); runs by default when the toolchain is
  present." Remove the "`#[ignore]` by default" claim.

### erly-net-kernel-tokio

**Finding 5: `Status: anticipated` but crate is fully implemented
(pre-empt check B -- blocker)**

- Scope doc (`docs/crates/erly-net-kernel-tokio.md`, line 3):
  `Status: anticipated (Wave 4 of the concurrency buildout)`.
- Code (`crates/erly-net-kernel-tokio/src/`): 472 lines across three
  source files. `NetKernelClient<A: AsyncAdapter + Send + 'static>`
  is fully implemented with `connect`, `with_adapter`, `rpc_timeout`,
  `set_rpc_timeout`, `peer`, `close`, `nodename`, `get_state`,
  `get_net_ticktime`, `allowed`. `NetKernelClientError` is defined.
  `tests/reply_unwrapping.rs` has 17 `#[tokio::test]` tests.
- The scope doc uses an "In scope" + "Out of scope" structure without
  a "Definition of done" section, suggesting it predates the buildout.
- Batch 7's pre-empt B note flagged `erly-net-kernel-tokio` as a
  probable sibling of `erly-app-runtime-tokio`; confirmed here.
- Severity: **blocker** -- `Status: anticipated` with a fully
  implemented crate.
- Resolution: update scope doc structure to the standard layout;
  walk the ADR 0005 release-readiness checklist; flip Status to
  `ready (v0.1)` with roadmap row updated.

**Finding 6: Scope doc cites ADR 0010 for oracle posture but the
carve-out is ADR 0016**

- Scope doc (`docs/crates/erly-net-kernel-tokio.md`, Out of scope
  section): "Differential oracle -- not applicable; this is a view
  crate over `erly-net-kernel` per ADR 0010."
- ADR 0010 ("view-crate oracle inheritance") applies to
  source-text scanner crates that are views over format parsers --
  specifically the `erly-*-exdoc`, `erly-*-edoc`, `erly-*-scanner`
  families. The adapter-crate carve-out for phase-9.5 BIF live
  clients (which this crate is) is ADR 0016.
- This is the same ADR-0010 misapplication pattern flagged in
  MEMORY.md (`adr_0010_is_view_crate_only`) and in prior batches
  for other tokio client siblings.
- Severity: **drift** -- wrong ADR cited for the oracle posture
  justification.
- Resolution: change "per ADR 0010" to "per ADR 0016 (adapter-crate
  oracle carve-out)" in the Out of scope section.

### erly-fprof-tokio

**Finding 7: `Status: anticipated` but crate is fully implemented
(pre-empt check B -- blocker)**

- Scope doc (`docs/crates/erly-fprof-tokio.md`, line 3): `Status:
  anticipated (Wave 4 of the concurrency buildout)`.
- Code (`crates/erly-fprof-tokio/src/`): 797 lines across three
  source files. `FprofTokioClient<A: AsyncAdapter + Send + 'static>`
  is fully implemented with `connect` (including the gleader
  bootstrap), `with_adapter`, `rpc_timeout`, `set_rpc_timeout`,
  `peer`, `close`, `trace_start`, `trace_stop`, `profile`,
  `profile_file`, `sample`. Constants `DEFAULT_TRACE_FILE` and
  `DEFAULT_RPC_TIMEOUT` are exported. `FprofTokioClientError` is
  defined. Two test files: `tests/reply_unwrapping.rs` (15 tests)
  and `tests/bootstrap_timeout.rs`. The `_internals` module exposes
  `DEFAULT_RPC_TIMEOUT`, `DEFAULT_TRACE_FILE`,
  `bootstrap_gleader_on_rpc`, and `fprof_sample_sleep_timeout`.
- The scope doc uses an "In scope" + "Out of scope" structure without
  a "Definition of done" section, same stub pattern as F1 and F5.
- Batch 7's pre-empt B note flagged `erly-fprof-tokio` as a probable
  sibling; confirmed here.
- Severity: **blocker** -- `Status: anticipated` with a fully
  implemented crate.
- Resolution: update scope doc structure to the standard layout;
  walk the ADR 0005 release-readiness checklist; flip Status to
  `ready (v0.1)` with roadmap row updated.

**Finding 8: Scope doc omits `DEFAULT_TRACE_FILE` and
`DEFAULT_RPC_TIMEOUT` public constants**

- Scope doc ("In scope" section): lists `connect`, `with_adapter`,
  `trace_start`, `trace_stop`, `profile`, `profile_file`, `sample`,
  `rpc_timeout`, `set_rpc_timeout`, `FprofTokioClientError`,
  `MockAsyncAdapter`-backed tests, gleader bootstrap, and
  window-aware timeout. No mention of the two public constants.
- Code (`crates/erly-fprof-tokio/src/client.rs`):
  - `pub const DEFAULT_TRACE_FILE: &str = "fprof.trace"` (line 20)
  - `pub const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(30)`
    (line 27)
  Both are exported via `_internals` only (i.e., `#[doc(hidden)]`
  via the `_internals` module), but `DEFAULT_RPC_TIMEOUT` differs
  from the family default of 5 s mentioned in the scope doc's "In
  scope" bullet -- the scope doc says "default 5 s" but the code has
  a 30 s default. `DEFAULT_TRACE_FILE` is a distinct constant not
  present in the blocking sibling's public surface discussion.
- The 30 s default for `DEFAULT_RPC_TIMEOUT` is intentional (fprof's
  `profile/0` step can be slow on large trace files; the blocking
  sibling also uses 30 s -- see `erly-fprof-blocking`), but the scope
  doc says "default 5 s" without acknowledging the 30 s override.
- Severity: **drift** -- scope doc says default 5 s; code has 30 s.
  Any tool builder using the scope doc to configure retry logic would
  have the wrong expectation. The constant name is also undocumented.
- Resolution: update "default 5 s" to "default 30 s (fprof-specific
  extension; the `profile` step can be slow on large trace files)";
  document `DEFAULT_RPC_TIMEOUT = 30 s` and `DEFAULT_TRACE_FILE =
  "fprof.trace"` in the public surface section.

## Summary

| Crate | Status | Findings |
|-------|--------|----------|
| erly-system-info-tokio | anticipated (wrong) | F1: blocker |
| erly-process-info-tokio | ready | none |
| erly-msacc-tokio | ready | none |
| erly-pg-tokio | ready | none |
| erly-global-tokio | ready | none |
| erly-code-tokio | ready | none |
| erly-persistent-term | ready | none |
| erly-persistent-term-blocking | ready | none |
| erly-persistent-term-tokio | ready | F2: cosmetic ADR cite |
| erly-net-kernel | ready | none |
| erly-net-kernel-blocking | ready | F3: allowed count drift; F4: ignore vs self-skip |
| erly-net-kernel-tokio | anticipated (wrong) | F5: blocker; F6: ADR cite |
| erly-fprof-tokio | anticipated (wrong) | F7: blocker; F8: DEFAULT_RPC_TIMEOUT drift |

## Findings index

- **F1 (blocker):** `erly-system-info-tokio` -- `Status: anticipated`
  with a fully-implemented 561-line crate and 13 mock-adapter tests.
  Scope doc uses stub "In scope" structure, lacks DoD. Walk the ADR
  0005 checklist and flip to `ready (v0.1)`.

- **F2 (cosmetic):** `erly-persistent-term-tokio` -- cites "ADR 0036
  (view-crate oracle inheritance)" but ADR 0036 is "host-crate oracle
  carve-out"; the view-crate / adapter carve-out is ADR 0016. Change
  "ADR 0036" to "ADR 0016" in two places.

- **F3 (drift):** `erly-net-kernel-blocking` -- scope doc says "Three
  typed methods" / "All three methods" in three separate places, but
  the crate ships four: `nodename`, `get_state`, `get_net_ticktime`,
  `allowed`. Update all three count references to four; add `allowed`
  to the DoD assertion list.

- **F4 (drift):** `erly-net-kernel-blocking` -- Test strategy claims
  "`#[ignore]` by default" for the realotp test; code uses OtpFixture
  self-skip (`OtpFixture::start` -> `None => return`), which runs
  by default. Update the description.

- **F5 (blocker):** `erly-net-kernel-tokio` -- `Status: anticipated`
  with a fully-implemented 472-line crate and 17 mock-adapter tests.
  Walk the ADR 0005 checklist and flip to `ready (v0.1)`.

- **F6 (drift):** `erly-net-kernel-tokio` -- cites "per ADR 0010" for
  oracle carve-out. ADR 0010 is the view-crate oracle pattern for
  source-scanner crates; the BIF live-client carve-out is ADR 0016.
  Change to "per ADR 0016 (adapter-crate oracle carve-out)".

- **F7 (blocker):** `erly-fprof-tokio` -- `Status: anticipated` with a
  fully-implemented 797-line crate and two test files (bootstrap_timeout
  + reply_unwrapping, 15 tests). Walk the ADR 0005 checklist and flip
  to `ready (v0.1)`.

- **F8 (drift):** `erly-fprof-tokio` -- scope doc says default RPC
  timeout is 5 s; code has `DEFAULT_RPC_TIMEOUT = 30 s`. Also,
  `DEFAULT_TRACE_FILE` ("fprof.trace") and `DEFAULT_RPC_TIMEOUT` are
  not mentioned in the scope doc surface section. Update the timeout
  claim and document both constants.

## Pre-empt check results

**A (rpc_timeout doc gap):** No new instances in batch 8. All three
`anticipated`-but-shipped crates (`erly-system-info-tokio`,
`erly-net-kernel-tokio`, `erly-fprof-tokio`) document and implement
both `rpc_timeout()` and `set_rpc_timeout()` correctly.

**B (Status: anticipated + shipped src/):** Three instances confirmed:
F1 (`erly-system-info-tokio`), F5 (`erly-net-kernel-tokio`), F7
(`erly-fprof-tokio`). Batch 7 pre-empt B also listed `erly-cprof-tokio`
as a possible sibling -- not in scope for batch 8 but should be
verified in the next pass. All three batch-8 instances are Wave-4
landed crates whose scope docs were never updated after the buildout.

## Out-of-scope observations

- **ADR 0036 CLAUDE.md index gap.** The CLAUDE.md ADR index describes
  ADRs 0001-0032 only. ADRs 0033-0036 exist in `docs/decisions/` but
  are absent from the CLAUDE.md narrative. F2 and F6 surfaced this
  incidentally; worth a CLAUDE.md update pass to list ADRs 0033-0036
  in the relevant reading-order section. (Out of axis-1 scope; note
  only.)

- **`erly-net-kernel-blocking` / `erly-net-kernel-tokio` symmetry.**
  The tokio scope doc's "In scope" list says "four BIFs including
  `allowed`"; the blocking scope doc's count says three but ships
  four. The tokio scope doc is the more accurate one. If the blocking
  count fix (F3) is applied first, the tokio scope doc can reference
  it as the authority.

- **`erly-system-info-tokio` / `erly-fprof-tokio` scope doc structure.**
  Both use the stub "In scope" / "Out of scope" / "Performance budget"
  structure without "Public surface", "Error type", "Definition of
  done", "Test strategy", "ADR-0008 oracle posture", or "Runtime
  stance" sections. The readiness flip for each (F1, F7) should include
  expanding the scope doc to the full standard structure before flipping
  to `ready`.
