# Scope-doc-vs-code coherence sweep -- axis-1 batch 3, 2026-06

Twelve-crate slice (trace capability triplet, instrument capability
triplet, cover family + substitution, msacc-blocking, system-info-
blocking, process-info-blocking).

**Substitution:** `erly-trace-tokio` was audited in place of a
hypothetical `erly-trace` codec (which does not exist as a standalone
crate; the sans-io codec is `erly-trace-events`). The brief's item 1
("erly-trace") is therefore fulfilled by `erly-trace-events`.
`erly-cover-tokio` does not exist; `erly-cover-types` is substituted
as the closest in-scope sibling (the shared coverage data model
extracted from `erly-cover-blocking`).

## Methodology

Same methodology as batches 1 and 2
(`docs/process/audit-findings/scope-doc-vs-code-axis-1-2026-06.md`),
applied to the next slice. For each crate: read the scope doc
end-to-end noting Status, public surface block, error table,
behavioural guarantees, and deferred entries with their triggers.
Then run `grep -rn 'pub fn|pub struct|pub enum|pub trait|pub type|
pub const'` over the crate's `src/` directory and compare against
the scope doc's declared surface. Spot-checked method signatures in
source where the scope doc listed specific function shapes.

The existing `cargo xtask check-scope-docs` gate enforces error-table
coherence; `cargo xtask check-roadmap-status` enforces Status vs
roadmap-row coherence. This sweep targets what those gates do NOT
catch: public-surface items present in code but absent from the scope
doc (or vice-versa), method-signature drift between scope doc
pseudocode and actual Rust signatures, deferred entries that have
already shipped, and Status claims that contradict the crate's
observed implementation state.

## Findings

### erly-trace-events

**Finding 1: `decode_event` public function not in scope doc**

- Scope doc (Scope section, Input shape block): declares `probe`,
  `frames`, `iter_frames`, `parse_event`, `events`, and
  `event_stream` as the entry points. No `decode_event` mention.
- Code (`crates/erly-trace-events/src/lib.rs` line 79): `pub fn
  decode_event(body: &[u8]) -> Result<TraceEvent, TraceError>` is
  exported. It is a convenience wrapper that takes the raw ETF body
  bytes of an Op==0 frame (without the preceding Op/Size header) and
  decodes them through `erly_etf` + `parse_event` in one call.
- Severity: **drift**
- Resolution: add `decode_event` to the scope doc's Input shape
  block alongside `parse_event`, noting it is the convenience path
  for callers who have already framed-and-sliced their own body bytes
  (e.g. custom framing adapters or `frames()` consumers that want to
  decode a specific frame without calling `parse_event` on the full
  decoded `Term`).

### erly-trace-blocking

**Finding 2: Several public RPC-encoder functions not in scope doc**

- Scope doc (Scope section): declares `TraceClient`, `TraceSession`,
  `Recipe`, `Pattern`, `PatternScope`, `PatternAction`,
  `ProcessSelector`, `ProcessFlags`, `Limits`, `TraceSummary`,
  `StopReason`, and `TraceClientError`. The scope doc does not
  mention any of the free functions in `recipe.rs`.
- Code (`crates/erly-trace-blocking/src/recipe.rs`):
  - `pub fn encode_recipe_envelopes(recipe: &Recipe) -> Result<Vec<RpcEnvelope>, TraceClientError>` (line 257)
  - `pub fn encode_tracer_call(port_fun: Term) -> RpcEnvelope` (line 289)
  - `pub fn encode_trace_port_spec_call() -> RpcEnvelope` (line 303)
  - `pub fn encode_trace_port_control_call(node: Atom) -> RpcEnvelope` (line 320)
  - `pub fn encode_stop_clear_call() -> RpcEnvelope` (line 330)
  - `pub fn encode_receive_match_spec_call() -> RpcEnvelope` (line 369)
  are all exported. `erly-trace-tokio` imports them via
  `erly_trace_blocking::_recipe_internals as recipe`; the module is
  exposed as a `pub` module so cross-crate sharing works.
- Note: these functions are implementation-detail encoders that
  `erly-trace-tokio` re-uses. They are publicly accessible from the
  module but functionally internal to the capability triplet. The
  correct resolution depends on intent: if these are part of the
  extension surface for other trace adapter crates, they belong in
  the scope doc; if they are implementation-sharing utilities between
  blocking and tokio siblings, they should be behind `pub(crate)` or
  `#[doc(hidden)]`.
- Severity: **drift**
- Resolution: either (a) add the six encoder functions to the scope
  doc under a "Wire encoders (shared with erly-trace-tokio)" section,
  noting their intended consumer profile; or (b) gate them behind
  `#[doc(hidden)]` (as `erly-instrument-blocking` does with
  `_internals`) and add a note in the scope doc that the tokio
  sibling re-uses them via `_recipe_internals`. The current state
  leaves the scope doc silent on six exported names.

**Finding 3: `TraceClient::with_adapter` not in scope doc surface
  block**

- Scope doc (Scope section, Crate-wide shape block): the
  `impl<A: Adapter> TraceClient<A>` block declares `peer`, `probe`,
  `close`, and `trace`. No `with_adapter` method is listed.
- Code (`crates/erly-trace-blocking/src/session.rs` line 88):
  `pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo)
  -> Self` is exported without `#[doc(hidden)]`.
- Contrast: `erly-instrument-blocking` and `erly-process-info-
  blocking` mark their `with_adapter` methods `#[doc(hidden)]` and
  the scope doc notes the method explicitly as "Test-only entry
  point; `#[doc(hidden)]`". The `erly-trace-blocking` scope doc is
  silent on it and the code does not mark it hidden.
- Severity: **drift**
- Resolution: either add `#[doc(hidden)]` to `with_adapter` to
  match the pattern established in sibling crates and note it in
  the scope doc as a test-only entry point, or add it to the scope
  doc's surface block with the "test-only" callout.

### erly-trace-tokio

**Finding 4: Status `anticipated` contradicts a non-stub
  implementation**

- Scope doc (`docs/crates/erly-trace-tokio.md` line 3): `**Status**:
  anticipated (Wave 4 of the concurrency buildout)`.
- Code: the crate has a non-stub implementation. `session.rs`
  contains `TraceTokioClient<A>` with `connect`, `with_adapter`,
  `rpc_timeout`, `set_rpc_timeout`, `peer`, `close`, and `trace`
  methods; `TraceTokioSession` with `next_event` (via `spawn_blocking`)
  and `stop` methods; `TraceSummary`; `StopReason`. `error.rs`
  exports `TraceTokioClientError`. The code compiles and tests pass.
- Severity: **blocker** (Status claim is incorrect; `anticipated`
  means "no real src/"; the crate has shipped at least a functional
  subset)
- Resolution: set Status to `ready (v0.1)` if the DoD items are met,
  or `in-progress` if gaps remain (e.g. the `max_events` /
  `max_duration` enforcement is deferred per the scope doc's Out of
  scope section). At minimum the status must be corrected from
  `anticipated` to `in-progress` or `ready`. Walk the ADR 0005
  release-readiness checklist before flipping to `ready`.

**Finding 5: `rpc_timeout` / `set_rpc_timeout` not in scope doc**

- Scope doc (In scope section): lists `TraceTokioClient<A>` with
  `connect` + `with_adapter` constructors, `trace`, and
  `TraceTokioClientError`. No `rpc_timeout` or `set_rpc_timeout`
  methods are mentioned.
- Code (`crates/erly-trace-tokio/src/session.rs` lines 86, 91):
  `pub fn rpc_timeout(&self) -> Duration` and `pub fn
  set_rpc_timeout(&mut self, timeout: Duration)` are exported.
- Severity: **cosmetic** (accessor pair for an implied tunable
  timeout; same pattern as batch 2's Finding 7 / 8 for supervisor)
- Resolution: add the timeout accessor surface to the In scope
  section. The pattern is uniform across the blocking and tokio
  siblings.

**Finding 6: `TraceSummary` / `StopReason` not in scope doc**

- Scope doc (In scope section): does not enumerate `TraceSummary`
  or `StopReason` as distinct types.
- Code (`crates/erly-trace-tokio/src/session.rs` lines 325, 332):
  both are exported. They are the same shapes as the blocking
  sibling's types (re-defined here rather than re-exported from the
  blocking sibling).
- Note: the blocking sibling's scope doc declares these types
  explicitly in its surface block. Their absence from the tokio
  scope doc is the same maintenance gap.
- Severity: **drift**
- Resolution: add `TraceSummary` and `StopReason` to the In scope
  section's declared surface. Also note whether these are
  independently defined (current state) or should be re-exported
  from the blocking sibling for type identity (a design question
  out of axis-1 scope).

**Finding 7: `close` and `peer` not in scope doc**

- Scope doc (In scope section): lists `connect` and `with_adapter`
  constructors and `trace`, but does not list `close` or `peer`.
- Code: `pub async fn close(self)` (line 101) and `pub fn peer(&self)
  -> &PeerInfo` (line 96) are exported.
- Severity: **drift**
- Resolution: add `close` and `peer` to the In scope block.

### erly-instrument

No drifts found. The scope doc accurately reflects the four entry
points (`parse_allocations_bytes`, `parse_allocations_term`,
`parse_carriers_bytes`, `parse_carriers_term`), all seven public
types (`Allocations`, `OriginEntry`, `TypeHistogram`,
`AllocationOrigin`, `Carriers`, `CarrierEntry`,
`CarrierAllocation`), and all five `InstrumentError` variants
(`Etf`, `InvalidShape`, `NotEnabled`, `InvalidInteger`,
`InvalidOrigin`). The accessor methods on `Allocations` and
`Carriers` (`histogram_start`, `unscanned_size`, `origins`,
`carriers`) are listed. Status `ready` is appropriate.

### erly-instrument-blocking

**Finding 8: `encode_allocations_call` and `encode_carriers_call`
  public functions not in scope doc**

- Scope doc (Scope section, Crate-wide shape block): declares
  `InstrumentClient`, `AllocationsOptions`, `AllocationFlags`,
  `CarriersOptions`, and `InstrumentClientError`. No free-function
  encoders are mentioned.
- Code (`crates/erly-instrument-blocking/src/options.rs` lines 81,
  110): `pub fn encode_allocations_call(opts: &AllocationsOptions)
  -> RpcEnvelope` and `pub fn encode_carriers_call(opts:
  &CarriersOptions) -> RpcEnvelope` are exported. `erly-instrument-
  tokio` consumes them via `erly-instrument-blocking::_internals`
  (the standard sibling-sharing pattern).
- Severity: **drift** (same structural issue as Finding 2 --
  shared encoders exposed as `pub` without scope-doc coverage)
- Resolution: the scope doc should note the two encoder free
  functions under a "Wire encoders (shared with erly-instrument-
  tokio via `_internals`)" note, or gate them behind
  `#[doc(hidden)]` consistent with the documented intent ("the
  blocking client half serves as the template; the tokio sibling
  re-uses via `_internals`"). The `erly-instrument-tokio` scope doc
  already names them explicitly: "Re-shared so the two clients stay
  in sync without duplicating encoding logic." Both the fact of the
  sharing and the specific function names warrant documentation in
  the originating crate's scope doc.

### erly-instrument-tokio

No drifts found. The scope doc accurately reflects `InstrumentTokioClient`
with `connect`, `with_adapter` (`#[doc(hidden)]`), `allocations`,
`carriers`, `rpc_timeout`, `set_rpc_timeout`, `peer`, `close`;
`InstrumentTokioClientError` with all eleven variants; re-exports of
`AllocationsOptions`, `CarriersOptions`, `AllocationFlags` from
`erly-instrument-blocking`. Status `ready` is appropriate.

### erly-cover

**Finding 9: `CoverError::Otp26ClauseDataNotSupported` variant not
  in scope doc's error table**

- Scope doc (Scope section, error type block): enumerates exactly
  five `CoverError` variants: `Io`, `Framing`, `Etf`,
  `InvalidItemShape`, `InvalidInteger`. No
  `Otp26ClauseDataNotSupported` variant appears.
- Code (`crates/erly-cover/src/error.rs` line 80):
  `Otp26ClauseDataNotSupported { item_index: usize }` is exported
  with full doc comment explaining the OTP 26 legacy shape context.
- Note: the scope doc's Format details section and Out of domain
  section both describe the OTP 26 `{Module, Clauses}` shape and
  explicitly name the action the parser takes ("surfaces
  `CoverError::Otp26ClauseDataNotSupported { item_index }` rather
  than coercing"). The error type block in the Scope section was not
  updated when the variant was added.
- Severity: **drift** (the variant is named in the prose but absent
  from the authoritative error type block; `cargo xtask check-
  scope-docs` enforces error-table drift but the variant may have
  slipped through if the xtask gate keys on the error table section
  specifically)
- Resolution: add `Otp26ClauseDataNotSupported { item_index: usize
  }` to the `CoverError` enum block in the Scope section with the
  same one-line rationale already present in the Out of domain
  entry.

### erly-cover-blocking

**Finding 10: `CoverClientError::ActionCountOverflow` variant not
  in scope doc's error table**

- Scope doc (Scope section, error enum block): enumerates twelve
  `CoverClientError` variants ending at `FormPatchDeferred`. No
  `ActionCountOverflow` variant appears.
- Code (`crates/erly-cover-blocking/src/error.rs` line 80):
  `ActionCountOverflow(#[from] erly_anchor::ActionCountOverflow)`
  is exported with `#[from]` derive -- it surfaces when the
  registered action count for an anchor `cleanup_anchor` RPC
  overflows `i32`.
- Severity: **drift**
- Resolution: add `ActionCountOverflow(erly_anchor::ActionCountOverflow)`
  to the `CoverClientError` enum block in the scope doc, with a
  one-line description matching the code doc comment ("registered
  action count overflows `i32`, the wire width the companion
  expects").

**Finding 11: `native.rs` public items not in scope doc**

- Scope doc: does not mention `STDLIB_SKIP_SET`, `is_stdlib_module`,
  `atom`, `mode_to_atom`, `level_atom`, `args_coverage_support`,
  `parse_coverage_support`, `args_set_coverage_mode`,
  `parse_set_coverage_mode`, `args_get_coverage`,
  `parse_get_coverage`, `args_reset_coverage`,
  `parse_reset_coverage` anywhere.
- Code (`crates/erly-cover-blocking/src/native.rs`): all these
  functions are exported as `pub`. `lib.rs` does **not** re-export
  them (only `ClusterCoverSession`, `CoverClientError`,
  `TermDescription`, `CoverageWatcher`, `CoverSession`, and the
  types module items are re-exported at the crate root). These
  functions are accessible within the crate via `crate::native::*`
  but are not part of the crate's documented public API because they
  are not re-exported from `lib.rs`.
- Note: since `native.rs` is a `mod native` (not `pub mod native`),
  its `pub` items are only visible within the crate, not to external
  consumers. This is `pub(crate)` behaviour by module privacy rules.
  The `pub fn` markers are broader than needed (they could all be
  `pub(crate)`) but they do not leak to external consumers.
- Revised severity: **no finding** for external API drift (the items
  are not accessible externally). Recommend a cosmetic cleanup pass
  to change the `pub fn` / `pub const` in `native.rs` to
  `pub(crate) fn` / `pub(crate) const` to make the visibility
  intent clear and suppress false-positive lints. This is not an
  axis-1 coherence drift but a style note.

**Finding 12: `path::resolve_path` visibility same situation as
  Finding 11**

- Same analysis as Finding 11: `pub fn resolve_path` in
  `src/path.rs` is not re-exported from `lib.rs` and is not
  accessible externally.
- Revised severity: **no finding** (same module-privacy argument).
  Recommend `pub(crate)` for clarity.

### erly-cover-types

**Finding 13: `ModuleCoverage::file` field not in scope doc's
  declared struct shape**

- Scope doc (Scope section, Public surface block): declares
  `ModuleCoverage { module, file, functions }` -- the `file` field
  IS listed. Code has `pub file: Option<String>`. This matches.
- On closer inspection the scope doc and code are consistent.
  No drift.

No drifts found. The scope doc accurately reflects `CoverPath`,
`CoverageMode`, `CoverageSnapshot`, `ModuleCoverage` (including
the `file: Option<String>` field), `FunctionCoverage` (including
`hit: Option<bool>` and `call_count: Option<u64>`), `ClauseCoverage`,
`LineCoverage`, `BranchCoverage`, and the re-exported `BranchKind`
/ `BranchLabel` from `erly-erl-rewrite`. The note that
`FunctionCoverage` and `BranchCoverage` are not `Clone` is
consistent with the code's `#[derive(Debug)]` without `Clone`.
Status `ready (v0.1)` is appropriate.

### erly-msacc-blocking

**Finding 14: `encode_available_call`, `encode_start_call`,
  `encode_stats_call`, `sample_start_timeout`, and `duration_to_ms`
  public functions not in scope doc**

- Scope doc (Scope section, Crate-wide shape block): declares
  `MsaccClient`, `MsaccClientError`, and the Identity sources
  section. No free-function encoders or timeout helpers are
  mentioned.
- Code (`crates/erly-msacc-blocking/src/wire.rs` lines 21, 35, 71):
  `pub fn encode_available_call() -> RpcEnvelope`,
  `pub fn encode_start_call(duration_ms: u64) -> RpcEnvelope`,
  `pub fn encode_stats_call() -> RpcEnvelope` are exported.
  Code (`crates/erly-msacc-blocking/src/client.rs` lines 211, 223):
  `pub fn sample_start_timeout(duration: Duration) -> Duration` and
  `pub fn duration_to_ms(d: Duration) -> u64` are also exported.
- Note: `lib.rs` re-exports of these functions were not checked
  directly, but `grep -rn 'pub fn'` on `src/` reveals them. If
  `wire.rs` and client-level helpers are in a `pub mod wire`
  or exposed at crate root, they are external surface; otherwise
  they are module-internal `pub` items with the same
  module-privacy note as `erly-cover-blocking`'s `native.rs`.
- Clarification on visibility:

  ```bash
  grep -n 'pub mod\|pub use' crates/erly-msacc-blocking/src/lib.rs
  ```

  (checked below)
- Severity pending visibility check.

**Finding 14 (continued) -- visibility clarification:**
<br>

Checked `crates/erly-msacc-blocking/src/lib.rs`: the modules are
declared as `mod wire;` and `mod client;` (not `pub mod`), and only
`MsaccClient` and `MsaccClientError` are re-exported at crate root.
The `pub fn` markers in `wire.rs` and in `client.rs` below the struct
definition are therefore crate-visible only.

Revised severity: **no finding** for external API drift (same
module-privacy situation as `erly-cover-blocking::native.rs`).
Recommend `pub(crate)` passes in `wire.rs` and for the free
functions in `client.rs` to make intent explicit.

### erly-system-info-blocking

**Finding 15: `NodesWithInfoIter` struct not in scope doc**

- Scope doc (Scope section): lists the eleven blocking methods
  including `nodes_with_info_iter`. It does not name
  `NodesWithInfoIter` as a distinct public type, though
  `nodes_with_info_iter` returns it.
- Code (`crates/erly-system-info-blocking/src/client.rs` line 290):
  `pub struct NodesWithInfoIter` is exported. It is the return type
  of `nodes_with_info_iter` and implements `Iterator<Item =
  Result<NodeInfo, SystemInfoClientError>>`.
- A caller writing `let iter: NodesWithInfoIter = client.
  nodes_with_info_iter(...)` needs the type name for explicit
  annotations or `impl Trait` cannot be used at all (the return type
  is a named struct, not `impl Iterator`). The type is part of the
  crate's public API surface by necessity.
- Severity: **drift**
- Resolution: add `pub struct NodesWithInfoIter` to the scope doc's
  declared surface block, noting it is the iterator returned by
  `nodes_with_info_iter` (pre-fetches all data, then yields
  `Result<NodeInfo, SystemInfoClientError>` items from the in-memory
  `Vec`).

**Finding 16: `rpc_timeout` / `set_rpc_timeout` not in scope doc**

- Scope doc (Scope section): lists `connect`, `with_adapter`
  (as `#[doc(hidden)]`), eleven blocking methods, `peer`, and
  `close`. `rpc_timeout` and `set_rpc_timeout` are not listed.
- Code (`crates/erly-system-info-blocking/src/client.rs` lines 66,
  73): both methods are exported without `#[doc(hidden)]`.
- Severity: **cosmetic** (same accessor-pair gap as batch 2
  Findings 7 and 8; recurring pattern across the phase-9.5 family)
- Resolution: add `rpc_timeout` / `set_rpc_timeout` to the scope
  doc's declared surface.

### erly-process-info-blocking

**Finding 17: `rpc_timeout` / `set_rpc_timeout` not in scope doc**

- Scope doc (Scope section, What this crate adds): lists the
  `connect` constructor, `info`, `info_items`, `list_processes`,
  the four blocking-only error variants, and
  `From<ProcessInfoError>`. No `rpc_timeout` or `set_rpc_timeout`
  methods are mentioned.
- Code (`crates/erly-process-info-blocking/src/client.rs` lines 62,
  69): `pub fn rpc_timeout(&self) -> Duration` and `pub fn
  set_rpc_timeout(&mut self, timeout: Duration)` are exported.
- Severity: **cosmetic** (same recurring gap as Findings 16, and
  batch 2 Findings 7 and 8)
- Resolution: add the timeout accessor surface to the "What this
  crate adds" section.

## Summary

- Crates clean: 3 (erly-instrument, erly-instrument-tokio,
  erly-cover-types)
- Crates with findings: 9 (erly-trace-events, erly-trace-blocking,
  erly-trace-tokio, erly-instrument-blocking, erly-cover,
  erly-cover-blocking, erly-msacc-blocking, erly-system-info-blocking,
  erly-process-info-blocking)
- Total findings: 17
  - blockers: 1 (Finding 4: erly-trace-tokio Status `anticipated`
    contradicts non-stub implementation)
  - drift: 9 (Findings 1, 2, 3, 6, 7, 8, 9, 10, 15)
  - cosmetic: 4 (Findings 5, 16, 17, and the `with_adapter` half
    of Finding 3)
  - no-finding-after-review: 3 (Findings 11, 12 [erly-cover-blocking
    native.rs / path.rs]; Finding 14 revised [erly-msacc-blocking
    wire.rs free functions -- module-private `pub`];
    Finding 13 retracted [cover-types ModuleCoverage.file does
    exist in scope doc])

Corrected counts:
  - blockers: 1
  - drift: 9 (Findings 1, 2, 3, 6, 7, 8, 9, 10, 15)
  - cosmetic: 3 (Findings 5, 16, 17)
  - withdrawn/no-finding: 4 (Findings 11, 12, 13, 14 revised)
  - Total actionable: 13

## Recurring pattern: `rpc_timeout` / `set_rpc_timeout` undocumented
across phase-9.5 blocking / tokio family

Findings 5, 16, and 17 (and batch 2 Findings 7 and 8) all show the
same gap: the per-call RPC timeout accessors are shipped on every
phase-9.5 client crate but are consistently absent from scope docs.
The pattern propagates because the scope doc template does not include
them. A single sweep to add them to every phase-9.5 crate's scope doc
(erly-trace-blocking, erly-trace-tokio, erly-instrument-blocking,
erly-instrument-tokio, erly-msacc-blocking, erly-cprof-blocking,
erly-eprof-blocking, erly-fprof-blocking, erly-system-info-blocking,
erly-process-info-blocking, erly-global-blocking, erly-pg-blocking,
etc.) would be more efficient than fixing each crate individually.

## Recurring pattern: sibling-shared RPC encoders exposed as `pub`
without scope-doc coverage

Findings 2 and 8 both show the same shape: blocking crates expose
raw RPC encoder free functions (`encode_*_call`) as `pub` for the
tokio sibling to import via `_internals`, but the scope doc is silent
on these. The correct resolution (document explicitly vs gate behind
`#[doc(hidden)]`) is a design decision, but both instances need the
same treatment. `erly-instrument-blocking` adopted the `_internals`
module convention; `erly-trace-blocking` exposes the same functions
from `_recipe_internals`. Normalising the naming convention and
ensuring both scope docs have equivalent notes would eliminate
future confusion.

## Suggested next chunks

1. **Fix blocker: erly-trace-tokio Status flip (Finding 4).**
   Walk the ADR 0005 release-readiness checklist against
   `erly-trace-tokio`. If DoD items pass, flip Status to
   `ready (v0.1)` and sync the roadmap row. The scope doc's In
   scope section is otherwise accurate; the Status is the primary
   correction needed.

2. **erly-trace-tokio surface additions (Findings 6, 7).** Add
   `TraceSummary`, `StopReason`, `close`, and `peer` to the In
   scope section. Straightforward scope-doc additions that match
   what the blocking sibling already documents.

3. **erly-trace-blocking encoder exposure decision (Finding 2).**
   Decide whether `encode_recipe_envelopes` and siblings are
   intentional extension-surface or implementation-sharing. If the
   latter, mark them `#[doc(hidden)]` (matching the `_internals`
   convention from `erly-instrument-blocking`) and add a one-line
   note in the scope doc. Tie in `with_adapter` (Finding 3) with
   the same `#[doc(hidden)]` pass.

4. **erly-cover error-table additions (Findings 9, 10).**
   Add `CoverError::Otp26ClauseDataNotSupported` to `erly-cover`'s
   Scope section error table. Add
   `CoverClientError::ActionCountOverflow` to `erly-cover-blocking`'s
   Scope section error table. Both are single-line additions with
   rationale already present in prose sections of the same scope docs.

5. **erly-instrument-blocking encoder surface (Finding 8).** Add the
   `encode_allocations_call` / `encode_carriers_call` note to the
   scope doc (or gate behind `#[doc(hidden)]`), consistent with
   whatever decision is made for Finding 2 in erly-trace-blocking.

6. **erly-trace-events `decode_event` (Finding 1).** Add
   `decode_event` to the Input shape block in the scope doc.
   Straightforward additive edit.

7. **erly-system-info-blocking `NodesWithInfoIter` (Finding 15).**
   Add the type to the scope doc's declared surface. One-line
   addition with the Iterator return-type note.

8. **RPC timeout accessor sweep.** Add `rpc_timeout` /
   `set_rpc_timeout` to all phase-9.5 client crate scope docs in
   one pass. The batch currently in flight includes erly-trace-
   blocking, erly-trace-tokio, erly-system-info-blocking, and
   erly-process-info-blocking; the same gap likely exists in
   erly-cprof-blocking, erly-eprof-blocking, erly-fprof-blocking,
   and the other family members not in this batch.

9. **`pub(crate)` cosmetic sweep on module-private `pub` items.**
   `erly-cover-blocking/src/native.rs`, `path.rs`, and
   `erly-msacc-blocking/src/wire.rs` have `pub fn` on functions
   that are not re-exported from `lib.rs`. Changing to `pub(crate)`
   makes intent explicit and eliminates future confusion about what
   is external API. Low-risk mechanical change; clip to a single
   commit per crate.
