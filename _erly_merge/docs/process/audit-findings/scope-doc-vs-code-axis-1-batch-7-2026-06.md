# Scope-doc-vs-code coherence sweep -- axis-1 batch 7, 2026-06

Twelve-crate slice (mnesia / dets / disk-log / app-runtime triplet /
erl-ast / erl-rewrite / erl-term + substitutions).

**Substitutions:** `erly-debug-info`, `erly-otp-version`, and
`erly-symbols-salsa` do not exist (no crate directory, no scope doc).
Replaced with `erly-cprof`, `erly-eprof`, and `erly-eprof-blocking`
(next unaudited crates in the profiler family).

**Final assignment:**

1. erly-mnesia
2. erly-dets
3. erly-disk-log
4. erly-app-runtime
5. erly-app-runtime-blocking
6. erly-app-runtime-tokio
7. erly-erl-ast
8. erly-erl-rewrite
9. erly-erl-term
10. erly-cprof (substituted)
11. erly-eprof (substituted)
12. erly-eprof-blocking (substituted)

**Axis-1 coverage status:** After batches 1-7, approximately 86 crates
remain unaudited. Batches 1-7 do NOT close axis 1.

## Methodology

Same methodology as batches 1-6 (`docs/process/audit-findings/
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
  blocking/tokio client crate in this batch.
- B) `Status: anticipated` with shipped `src/`: checked all anticipated
  crates workspace-wide (finding B1 below).

## Findings

### erly-mnesia

No drift. Public API matches the scope doc exactly:
`open`, `MnesiaDirectory`, `Schema`, `Cstruct`, `TableType`,
`AccessMode`, `Storage`, `StorageLayout`, `IndexSpec`,
`DirectoryState`, `TableView`, `DclOp`, `MnesiaError`,
`parse_schema`, `parse_dcd`, `parse_dcl`, `parse_disc_only`,
`Cstruct::storage_for_node` -- all present and shaped as documented.
Status: `ready`. Clean.

### erly-dets

No drift. Public API matches the scope doc exactly: `probe`,
`parse`, `parse_permissive`, `DetsFile`, `DetsObject`, `DetsHeader`,
`ClosedStatus`, `TableType`, `HashMethod`, `DetsError` -- all
present and shaped as documented. Status: `ready`. Clean.

### erly-disk-log

No drift. Public API matches the scope doc exactly: `probe`,
`parse_segment`, `parse_index`, `parse_size`, `DiskLogSegment`,
`SegmentHeader`, `SegmentStatus`, `DiskLogEntry`, `DiskLogIndex`,
`DiskLogSize`, `DiskLogError` -- all present and shaped as
documented. Status: `ready`. Clean.

### erly-app-runtime

No drift. Seven encoders (`encode_which_applications_call`,
`encode_which_applications_with_timeout_call`,
`encode_loaded_applications_call`, `encode_get_all_env_call`,
`encode_get_all_key_call`, `encode_get_application_call`,
`encode_get_key_call`), six decoders (the scope doc says five but
`parse_loaded_applications_reply` is a named separate export that
delegates to the same decoder as `parse_which_applications_reply` --
the doc describes this explicitly and accurately), all type shapes
(`ApplicationEntry`, `PidOrModule`, `ApplicationKey`,
`ApplicationKeyValue`, `AppKeys`, `AppTimeout`, `IntegerOrInfinity`,
`ModCallback`, `StartPhase`, `AppRuntimeError`, `ErrorKey`,
`RpcEnvelope`), and the `TermDescription` re-export are present and
shaped as documented. Status: `ready`. Clean.

### erly-app-runtime-blocking

**Finding 1: `rpc_timeout()` / `set_rpc_timeout()` claimed in scope doc
but absent from public API (pre-empt check A)**

- Scope doc (Scope section, "What this crate adds"): "Per-client RPC
  timeout accessors: `rpc_timeout() -> Duration` and
  `set_rpc_timeout(Duration)` (default 5 s; applies to every blocking
  method)."
- Code (`crates/erly-app-runtime-blocking/src/client.rs`): the only
  timeout-related method is `with_rpc_timeout(mut self, timeout:
  Duration) -> Self` at line 68, marked `#[doc(hidden)]` and
  described as "Only for testing." There is no public `rpc_timeout()`
  getter or `set_rpc_timeout()` setter on `AppRuntimeClient`.
  The underlying `BlockingClient` has both (at
  `erly-rpc-blocking/src/client.rs:86,93`) but they are not
  delegated to or re-exposed on `AppRuntimeClient`.
- Severity: **drift** -- scope doc describes a public accessor surface
  that does not exist. Tool builders following the scope doc to
  configure a custom timeout cannot call `rpc_timeout()` /
  `set_rpc_timeout()` on an `AppRuntimeClient`.
- Resolution: either (a) expose `pub fn rpc_timeout(&self) ->
  Duration` and `pub fn set_rpc_timeout(&mut self, timeout:
  Duration)` delegating to `self.0.rpc_timeout()` /
  `self.0.set_rpc_timeout(timeout)` (matches every other blocking
  client sibling -- e.g. `EprofClient` at lines 179-191 of
  `erly-eprof-blocking/src/client.rs` which properly delegates both),
  or (b) update the scope doc to match the current `with_rpc_timeout`
  builder pattern and note the asymmetry with siblings.
  Option (a) is the right fix: `AppRuntimeClient` is the only
  phase-9.5 blocking client lacking the two standard timeout
  accessors; the scope doc documents the intended shape correctly.

### erly-app-runtime-tokio

**Finding 2: `Status: anticipated` but crate is fully implemented
(pre-empt check B -- blocker)**

- Scope doc (`docs/crates/erly-app-runtime-tokio.md`, line 3):
  `Status: anticipated (Wave 4 of the concurrency buildout)`.
- Roadmap (`docs/design/02-roadmap.md`, Wave-4 section):
  `erly-app-runtime-tokio` is listed under "Landed" in the Wave-4
  async capability client tier -- "Landed: `erly-supervisor-tokio`,
  `erly-pg-tokio`, ..., `erly-app-runtime-tokio`, ...".
- Code (`crates/erly-app-runtime-tokio/src/`): 731 lines total.
  `AppRuntimeClient<A: AsyncAdapter>` is fully implemented with
  `connect`, `with_adapter`, `rpc_timeout`, `set_rpc_timeout`,
  `peer`, and all seven BIF methods (`which_applications`,
  `which_applications_with_timeout`, `loaded_applications`,
  `get_all_env`, `get_all_key`, `get_application`, `get_key`) wired
  through `AsyncClient::run_rpc`. `AppRuntimeClientError` is fully
  defined with all variants including `From<DriveError<A::Error>>` and
  `From<AppRuntimeError>`.
- Tests (`crates/erly-app-runtime-tokio/tests/reply_unwrapping.rs`):
  207 lines, 10 `#[tokio::test]`-gated tests covering reply-shape
  envelopes for each BIF.
- Gap vs DoD: scope doc requires a `realotp.rs` integration test file
  (`tests/realotp.rs`). That file does not exist. All other DoD items
  appear met (seven BIF methods, error type, `From` impls, mock-adapter
  tests via `reply_unwrapping.rs`).
- Severity: **blocker** -- `Status: anticipated` with a fully
  implemented crate is the false-anticipated pattern. The scope doc
  and roadmap are contradictory (roadmap says landed; scope doc says
  anticipated). The crate must not remain at `anticipated` status.
- Resolution: The `realotp.rs` integration test must be added (mirrors
  the blocking sibling's `tests/realotp.rs`; drives each BIF against
  an ephemeral OTP node via `OtpFixture`), then the scope doc must be
  flipped to `Status: ready (v0.1)` with the corresponding roadmap row
  update. Given the crate is already in the Wave-4 "Landed" list, this
  is a test-file gap + status-flip, not a full buildout.

### erly-erl-ast

**Finding 3: `for_equivalence`, `AnnoError`, `EndLocation` exported
but absent from the Entry points surface section**

- Scope doc (Entry points section): documents three entry points
  (`parse_forms`, `parse_form`, `print_module` / `print_form`).
  The Scope section names `Anno` and `AnnoError` only in the
  error-variant context (`BadAnnotation { source: AnnoError }`),
  and does not document `EndLocation` or `for_equivalence` anywhere.
- Code (`crates/erly-erl-ast/src/lib.rs` lines 39-51):
  ```
  pub use anno::{Anno, AnnoError, EndLocation};
  pub use equivalence::for_equivalence;
  ```
  All three are unconditionally public (no `#[doc(hidden)]`).
  `for_equivalence` normalises a `Module` for structural-equivalence
  comparison (strips annotations, canonicalises literals). `AnnoError`
  is the typed decode error for annotation terms. `EndLocation` is the
  optional end-of-span coordinates struct used by `Anno`.
- Note: `parse_clause`, `parse_expr`, `parse_function_type`,
  `parse_type_constraint`, `parse_type_expr` are also public in their
  source files but are re-exported under `#[doc(hidden)]` in lib.rs
  (lines 62-65) with an explicit rationale comment about integration
  tests. Those are correctly excluded from the scope doc.
- Severity: **drift** -- `for_equivalence` is a public function
  consumers can call, and `EndLocation` / `AnnoError` are public types
  consumers reference. None appear in the scope doc's surface
  description.
- Resolution: add `EndLocation`, `AnnoError`, and `for_equivalence` to
  the Entry points / public surface section. `EndLocation` belongs
  under the `Anno` description (it is the type of `Anno::end`).
  `AnnoError` belongs in the `ParseError` error section (already
  cited as a source type; should also be noted as a standalone
  exported type since consumers may need to match on it). `for_
  equivalence` warrants a brief entry noting its role (structural
  normalisation for round-trip comparison; not part of the primary
  parse pipeline but exported for consumers writing equivalence
  tests). The `#[doc(hidden)]` parse-internal re-exports are
  deliberately excluded; document the design note from the comment
  (integration test vs inline) in the Open questions section to track
  the resolution.

### erly-erl-rewrite

No drift. Public API matches the scope doc exactly: `run_passes`,
`Pass` trait, `DesugarBooleanOps`, `Instrument`, `BumpCall`,
`BumpArgsTemplate`, `InstrumentContext`, `InstrumentSite`,
`Uninstrument`, `BranchKind`, `BranchLabel`, `RewriteError` --
all present and shaped as documented.
`is_guard_test`, `CustomBumpArgs` (a pub type alias),
`walk_module_bodies_no_guards`, and `walk_expr_bottom_up` are
public in their source files but are NOT re-exported from `lib.rs`
and are therefore not part of the public crate API. No drift.
Status: `ready`. Clean.

### erly-erl-term

No drift. Public API matches the scope doc exactly: `probe`,
`parse_terms`, `parse_term`, `print_term`, `print_terms`,
`ParseError`, `ParseErrorKind`, and the `Term` re-export from
`erly-etf` -- all present and shaped as documented.
`Token`, `TokenKind`, and `tokenize` are public in `tokenize.rs`
but are not re-exported from `lib.rs`; not part of the public API.
Status: `ready`. Clean.

### erly-cprof

No drift. Public API matches the scope doc exactly: `probe`,
`parse_bytes`, `parse_term`, `CprofAnalysis`, `CprofModule`,
`CprofFunction`, `CprofMfa` (alias for `erly_symbols::Mfa`),
`CprofError` -- all present and shaped as documented.
`CprofModule::hidden_call_count()` is present in code (lines 120-129
of `types.rs`) and documented in the scope doc's API block.
Status: `ready`. Clean.

### erly-eprof

No drift. Public API matches the scope doc exactly: `probe`, `open`,
`parse`, `EprofAnalysis`, `EprofMode`, `EprofProcess`, `EprofRow`,
`EprofTotalRow`, `EprofMfa`, `EprofPid`, `EprofError` -- all present
and shaped as documented. The scope doc's `EprofError::Io` note
("illustrative; uses `std::io::Error` not `ErrorKind`") accurately
reflects the code (line 17 of `error.rs` uses `std::io::Error`
without `PartialEq`). Status: `ready`. Clean.

### erly-eprof-blocking

**Finding 4: `EprofClient::probe()` method not in scope doc**

- Scope doc (Scope section, crate-wide shape): the `impl<A: Adapter>
  EprofClient<A>` block lists `sample`, `start`, `log`,
  `start_profiling`, `stop_profiling`, `analyze`, `analyze_procs`,
  `stop`, `rpc_timeout`, `set_rpc_timeout`, `peer`, `close`. No
  `probe` method appears anywhere in the scope doc.
- Code (`crates/erly-eprof-blocking/src/client.rs` line 220):
  `pub fn probe(&mut self) -> Result<Atom, EprofClientError>`.
  The method sends an `erlang:node/0` RPC to verify connectivity
  without starting eprof, and serves as a sentinel for
  `OtpFixture::connect_live_with_retry` in realotp tests.
- Severity: **drift** -- a public, production-usable connectivity
  check method on the client type is undocumented.
- Resolution: add `pub fn probe(&mut self) -> Result<Atom,
  EprofClientError>` to the scope doc's API surface block, noting
  it sends `erlang:node/0` and returns the peer's node atom on
  success. Position it alongside `peer()` and `close()` as a
  connection-management method.

## Summary

| Crate | Status | Findings |
|-------|--------|----------|
| erly-mnesia | ready | none |
| erly-dets | ready | none |
| erly-disk-log | ready | none |
| erly-app-runtime | ready | none |
| erly-app-runtime-blocking | ready | F1: rpc_timeout drift |
| erly-app-runtime-tokio | anticipated (wrong) | F2: blocker -- fully shipped, needs flip |
| erly-erl-ast | ready | F3: for_equivalence/EndLocation/AnnoError undocumented |
| erly-erl-rewrite | ready | none |
| erly-erl-term | ready | none |
| erly-cprof | ready | none |
| erly-eprof | ready | none |
| erly-eprof-blocking | ready | F4: probe() undocumented |

## Findings index

- **F1 (drift):** `erly-app-runtime-blocking` -- scope doc claims
  `rpc_timeout()` / `set_rpc_timeout()` as public accessors; code
  has only `with_rpc_timeout` (`#[doc(hidden)]`). Expose the two
  standard accessors to match sibling crates and the scope doc's
  stated surface.

- **F2 (blocker):** `erly-app-runtime-tokio` -- `Status: anticipated`
  but crate is fully implemented (7 BIF methods, connect, error type,
  10 mock-adapter tests). Roadmap already lists it under Wave-4
  "Landed". Missing only: `tests/realotp.rs` integration test file.
  Add the realotp test and flip status to `ready (v0.1)`.

- **F3 (drift):** `erly-erl-ast` -- `for_equivalence`,
  `EndLocation`, `AnnoError` are unconditionally public exports not
  documented in the Entry points / surface section. Add each with a
  one-line description.

- **F4 (drift):** `erly-eprof-blocking` -- `EprofClient::probe()`
  is a documented, unconditionally public method absent from the
  scope doc's API surface block. Add it.

## Pre-empt check results

**A (rpc_timeout doc gap):** Found one instance (F1,
`erly-app-runtime-blocking`). The tokio sibling
(`erly-app-runtime-tokio`) correctly exposes and documents both
`rpc_timeout()` and `set_rpc_timeout()`. The blocking crate is
the outlier; fix is to expose the same two accessors. All other
batch-7 blocking/tokio clients (`erly-eprof-blocking`) correctly
document and implement both accessors.

**B (Status: anticipated + shipped src/):** Found one instance (F2,
`erly-app-runtime-tokio`). Workspace-wide scan identified five
anticipated crates with non-trivial `src/`:
`erly-app-runtime-tokio`, `erly-fprof-tokio`, `erly-net-kernel-tokio`,
`erly-cprof-tokio`, `erly-system-info-tokio`. Only
`erly-app-runtime-tokio` is in this batch's scope. The other four
are flagged here for the next audit pass (or a targeted follow-up):
they may be in the same state (Wave-4 landed, status not flipped) and
should be verified before any of them is consumed as `anticipated`.

## Resolution status (batch-6 + batch-7 closure wave)

All non-blocker findings resolved:

- F1 (erly-app-runtime-blocking, rpc_timeout drift): code change landed --
  rpc_timeout() and set_rpc_timeout() now exposed; scope doc updated.
- F2 (erly-app-runtime-tokio, Status blocker): **deferred to a dedicated
  readiness chunk.** Requires adding tests/realotp.rs integration test and
  walking the ADR 0005 release-readiness checklist. Not in scope for this
  wave.
- F3 (erly-erl-ast, for_equivalence/EndLocation/AnnoError): scope doc updated.
- F4 (erly-eprof-blocking, probe() -- duplicate of batch-6 F3): scope doc
  already updated as part of the batch-6 F3 resolution.
