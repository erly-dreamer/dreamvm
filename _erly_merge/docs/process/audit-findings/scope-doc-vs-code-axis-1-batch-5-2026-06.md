# Scope-doc-vs-code coherence sweep -- axis-1 batch 5, 2026-06

Twelve-crate slice (cluster + dist-pool + anchor + epmd + pg + io):

1. erly-cluster-fanout
2. erly-dist-pool-blocking
3. erly-dist-pool-tokio
4. erly-anchor
5. erly-epmd
6. erly-epmd-blocking
7. erly-epmd-tokio
8. erly-pg
9. erly-pg-host-core
10. erly-pg-host-blocking
11. erly-pg-host-tokio
12. erly-io-host-core

No substitutions. All twelve crates have real `src/` directories.

## Methodology

Same methodology as batches 1-4 (`docs/process/audit-findings/
scope-doc-vs-code-axis-1-2026-06.md`), applied to the next slice.
For each crate: read the scope doc end-to-end noting Status, public
surface block, error table, behavioural guarantees, and deferred
entries with their triggers. Then run `grep -rn 'pub fn|pub struct|
pub enum|pub trait|pub type|pub const'` over the crate's `src/`
directory and compare against the scope doc's declared surface.
Spot-checked method signatures in source where the scope doc listed
specific function shapes.

The existing `cargo xtask check-scope-docs` gate enforces error-table
coherence; `cargo xtask check-roadmap-status` enforces Status vs
roadmap-row coherence. This sweep targets what those gates do NOT
catch: public-surface items present in code but absent from the scope
doc (or vice-versa), method-signature drift between scope doc
pseudocode and actual Rust signatures, deferred entries that have
already shipped, and Status claims that contradict the crate's
observed implementation state.

## Findings

### erly-cluster-fanout

**Finding 1: `fan_out` signature in scope doc differs from code on
  two axes (blocker)**

- Scope doc (Public surface block, line 78):
  ```
  pub fn fan_out<F, R>(&mut self, op: F) -> FleetResult<R>
  where
      F: FnMut(&mut erly_cluster::Session<'_, A>)
          -> Result<R, erly_cluster::SessionError<A::Error>>;
  ```
  No `timeout` parameter; bound is `FnMut`.
- Code (`crates/erly-cluster-fanout/src/session.rs` line 99):
  ```
  pub fn fan_out<F, R>(&mut self, op: F, timeout: Duration) -> FleetResult<R>
  where
      F: Fn(&mut Session<'_, A>) -> Result<R, SessionError<A::Error>>
          + Send + Sync + Clone + 'static,
  ```
  Takes an explicit `timeout: Duration` second argument; bound is `Fn
  + Send + Sync + Clone + 'static`.
- Severity: **blocker** (callers constructing closures as `FnMut` or
  calling with no timeout arg will fail to compile)
- Resolution: update the scope doc's `fan_out` signature to match the
  actual code: add `timeout: Duration` and change the bound to `Fn +
  Send + Sync + Clone + 'static`. Update the fan_out prose section to
  mention the per-call timeout enforcement.

**Finding 2: `nodes_connected_view` method in code but absent from
  scope doc**

- Scope doc (Public surface block): lists `nodes_view` but does not
  mention `nodes_connected_view`.
- Code (`crates/erly-cluster-fanout/src/session.rs` line 186):
  `pub fn nodes_connected_view(&mut self, timeout: Duration) ->
  FleetResult<Vec<NodeName>>` is exported. It delegates to
  `Session::nodes_connected` (uses `erlang:nodes(connected)`, which
  includes hidden nodes). `cluster_topology` and `partition_view` both
  delegate to `nodes_connected_view` (not `nodes_view`), so this
  method is load-bearing.
- Severity: **drift**
- Resolution: add `nodes_connected_view` to the Public surface block.
  Also update the "Hidden-node caveat" note in the `partition_view`
  section: the caveat claims `erlang:nodes()` (visible-only) is used,
  but the code calls `erlang:nodes(connected)` via `nodes_connected`.
  This is the correct posture for partition diagnostics (per batch 2's
  `feedback_partition_view_needs_nodes_connected` memory entry), but
  the scope doc still says "v0.1 considers only peers currently in
  `PeerState::Up`" and the hidden-node caveat text should be updated
  to reflect that hidden nodes ARE visible via `nodes(connected)`.

### erly-dist-pool-blocking

No drifts found. The public surface -- `Pool::with_connector`,
`with_liveness_probe`, `add_peer`, `remove_peer`, `peer_count`,
`peers`, `healthy_count`, `with_peer`, `fan_out`, `poll_events`,
`shutdown`; the shared type re-exports from `erly-dist-pool-types`
(`PoolConfig`, `ReconnectPolicy`, `PoolEvent`, `PeerDownReason`,
`PeerSnapshot`, `PeerState`, `FanOutResult`, `FanOutError`,
`SkipReason`, `PoolError`, `ConnectError`, `ShutdownResult`); and
the documented struct fields -- all match the scope doc's declared
surface. DoD checkboxes are all ticked. Status `ready (v0.1)` is
appropriate.

### erly-dist-pool-tokio

**Finding 3: `erly-dist-pool-tokio` Status `in progress` while DoD
  is substantially complete**

- Scope doc (`docs/crates/erly-dist-pool-tokio.md` line 2): `Status:
  in progress (Wave 3 of the concurrency buildout)`.
- Code: the crate has a complete non-stub implementation. All items
  in the "What's in v0.1" section are shipped: `TaskPerPeer` layout,
  `Multiplexed` layout with per-peer `catch_unwind`, per-peer
  reconnect-policy override, graceful shutdown, `poll_events`,
  `subscribe_events`, cancellation-state-safety, cheaply-cloneable
  `Pool`, and the `console` feature. The DoD checklist has five open
  (non-blocking) checkboxes: sibling-equivalence test, idle-CPU
  benchmark, 10K concurrent stress test, tokio-console smoke test,
  and the ADR-0005 readiness-checklist walk.
- Severity: **drift** (Status needs walking the ADR-0005 readiness
  checklist before flipping; the open DoD checkboxes are all
  deferred-with-engineering-reason items, not blocking gaps). The
  Status should be `ready (v0.1)` once the ADR-0005 checklist is
  walked, or at minimum the scope doc should reflect the
  current implementation completeness with the remaining items
  explicitly classified as deferred-with-trigger.
- Note: this is not an `anticipated`-with-src blocker (the Status is
  `in progress`, not `anticipated`). The question is whether `in
  progress` is still accurate given the shipped surface.
- Resolution: walk the ADR-0005 release-readiness checklist. If all
  DoD items are either ticked or have explicit deferred-with-trigger
  classifications, flip Status to `ready (v0.1)` and sync the roadmap
  row.

**Finding 4: `erly-dist-pool-tokio` public surface partially
  undeclared in scope doc**

- Scope doc (Public surface block): declares `with_connector`,
  `add_peer`, `add_peer_with_policy`, `remove_peer`, `peer_count`,
  `peers`, `healthy_count`, `with_peer`, `fan_out`, `poll_events`,
  `subscribe_events`, `shutdown`. The shared type re-exports from
  `erly-dist-pool-types` are listed. `PoolLayout` is declared.
- Code: all the declared methods exist and match the scope doc
  signatures. No undeclared methods were found.
- No additional drift beyond Finding 3.

### erly-anchor

**Finding 5: `args_cleanup_anchor` and `args_update_anchor` exported
  at crate root but absent from scope doc**

- Scope doc (Public surface block): lists `Anchor`, `CleanupAction`,
  the six `impl Anchor` methods, `AnchorError`, `OrphanState`,
  `CompanionError`. No `args_cleanup_anchor` or `args_update_anchor`
  functions are mentioned anywhere in the scope doc.
- Code (`crates/erly-anchor/src/lib.rs` lines 60): `pub use
  encoding::{args_cleanup_anchor, args_update_anchor}` at the crate
  root. The re-export comment explains they are provided for
  `erly-cover-blocking` consumers that stash only the `anchor_pid`
  rather than the full `Anchor` handle.
- Severity: **drift** (two exported functions invisible in the scope
  doc)
- Resolution: add `args_cleanup_anchor` and `args_update_anchor` to
  the scope doc's Public surface block under a "Low-level argument
  builders (re-exported for consumers that hold only the anchor pid)"
  section, with a brief note matching the re-export comment's
  rationale.

**Finding 6: `MIN_COMPANION_VERSION` const exported but not in Public
  surface block**

- Scope doc (Public surface block): `MIN_COMPANION_VERSION` is
  mentioned in the behavioural guarantees prose (lines 453-465) but
  does not appear in the formal Public surface block.
- Code (`crates/erly-anchor/src/lib.rs` line 53): `pub use
  anchor::{Anchor, MIN_COMPANION_VERSION, min_cleanup_timeout}` --
  the const is re-exported at crate root.
- Severity: **cosmetic** (mentioned in prose but not in the formal
  surface block)
- Resolution: add `pub const MIN_COMPANION_VERSION: u32` to the
  Public surface block with a one-line note that it is the
  compile-time minimum companion library version the crate enforces.

**Finding 7: `min_cleanup_timeout` listed as an associated method on
  `Anchor` in scope doc but is a free function in code**

- Scope doc (Public surface block, line 209): lists
  `pub fn min_cleanup_timeout(action_count: usize) -> Duration` inside
  the `impl<'a, A: erly_erldist::Adapter> Anchor<'a, A> { }` block.
- Code (`crates/erly-anchor/src/anchor.rs` line 48): `pub fn
  min_cleanup_timeout(action_count: usize) -> Duration` is a
  module-level free function. The re-export in `lib.rs` is
  `pub use anchor::{Anchor, MIN_COMPANION_VERSION, min_cleanup_timeout}`,
  which confirms it is a free function at the crate root, not an
  associated method.
- Severity: **drift** (the calling convention differs: `Anchor::
  min_cleanup_timeout(n)` vs `erly_anchor::min_cleanup_timeout(n)`)
- Resolution: move `min_cleanup_timeout` out of the `impl Anchor { }`
  block in the scope doc and list it as a free function. The semantic
  is unchanged; only the call site is wrong in the doc.

**Finding 8: `ActionFailure` struct exported but absent from scope
  doc's Public surface block**

- Scope doc: `ActionFailure` is referenced as the element type of
  `CompanionError::CleanupFailed { failures: Vec<ActionFailure> }`
  (line 343) but the struct's fields (`action: Term`, `reason: Term`)
  are never declared.
- Code (`crates/erly-anchor/src/error.rs` line 20): `pub struct
  ActionFailure { pub action: Term, pub reason: Term }` is exported.
- Severity: **drift**
- Resolution: add `ActionFailure { action: Term, reason: Term }` to
  the Error type section of the scope doc's Public surface block,
  alongside `OrphanState` and `CompanionError`.

### erly-epmd

**Finding 9: `best_version`, `OUR_DIST_HIGH`, `OUR_DIST_LOW` exported
  but not in scope doc**

- Scope doc (Scope section): lists the eight entry point functions,
  `RegisterRequest`, `PortResponse`, `NamesResponse`, `KillResponse`,
  `NodeRegistration`, `NodeType`, `Protocol`, and `EpmdError`. The
  `negotiate` module's exports are never mentioned.
- Code (`crates/erly-epmd/src/lib.rs` line 27):
  `pub use negotiate::{OUR_DIST_HIGH, OUR_DIST_LOW, best_version}` --
  all three are re-exported at crate root.
  `crates/erly-epmd/src/negotiate.rs`:
  - `pub const OUR_DIST_LOW: u16 = 6;`
  - `pub const OUR_DIST_HIGH: u16 = 6;`
  - `pub fn best_version(their_low: u16, their_high: u16) -> u16`
  These are the version-negotiation helpers that adapters
  (`erly-epmd-blocking`, `erly-epmd-tokio`) use to compute the
  negotiated dist version when calling `RegisterRequest` with custom
  version fields.
- Severity: **drift** (three exported items wholly absent from scope
  doc)
- Resolution: add `OUR_DIST_HIGH`, `OUR_DIST_LOW`, and `best_version`
  to the scope doc's Entry points section. The dist-version
  negotiation context is already mentioned (`highest_version` /
  `lowest_version` in `RegisterRequest`); these three items belong in
  the same neighbourhood with a note that they are utilities for
  adapters computing negotiated version ranges.

### erly-epmd-blocking

No drifts found. The public surface -- `register`, `port_please`,
`names`, `kill`; `EpmdRegistration` with `creation`, `name`,
`listen_port`, `poll_alive`, `into_inner`, and `Drop`; `ConnectOptions`
with `default()` and `from_env()`; `AddressFamily`; `TimeoutStage`;
`CloseStage`; `EpmdBlockingError` with all twelve variants -- matches
the scope doc declarations. DoD checkboxes are ticked. Status `ready`
is appropriate.

### erly-epmd-tokio

No drifts found. The public surface -- `EpmdClient` with `new`,
`addr`, `port_please`, `names`, `kill`, `register`; `EpmdRegistration`
with `creation`, `name`, `listen_port`, `into_inner`, `Drop`, and
`PartialEq/Eq`; `EpmdTokioError` with all nine variants; `TimeoutStage`;
`CloseStage`; and the re-exports from `erly-epmd` (`RegisterRequest`,
`PortResponse`, `NamesResponse`, `KillResponse`, `NamesEntry`,
`NodeType`, `OUR_DIST_HIGH`, `OUR_DIST_LOW`, `best_version`) -- all
match the exported surface. DoD checkboxes are ticked. Status
`ready (v0.1)` is appropriate.

### erly-pg

No drifts found. The scope doc's declared surface -- the three
encoders (`encode_which_groups_call`, `encode_get_members_call`,
`encode_get_local_members_call`), the two decoders
(`parse_which_groups_reply`, `parse_get_members_reply`) plus
`parse_get_local_members_reply` re-export alias, `default_scope()`,
`RpcEnvelope`, and `PgError` with its three variants -- matches the
exported surface in `lib.rs`. Status `ready (ADR 0017 pair)` is
appropriate.

**Workspace-wide pattern note (rpc_timeout / set_rpc_timeout):**
`erly-pg-blocking` ships `rpc_timeout` / `set_rpc_timeout` on
`PgClient` (confirmed at `crates/erly-pg-blocking/src/client.rs`
lines 61-69) but the `erly-pg-blocking` scope doc makes no mention
of these accessors. Same recurring gap documented in batches 2 and 3
across the phase-9.5 blocking family. Additionally, `peer` and `close`
methods and the `with_adapter` test constructor are present in
`erly-pg-blocking` code but the scope doc's "What this crate adds"
section does not enumerate them explicitly. This is noted as a
recurring workspace-wide pattern rather than a separate numbered
finding.

### erly-pg-host-core

No drifts found. The scope doc's declared surface -- `PgHost<M>` with
`with_substrate`, `scope`, `self_pid`, `mailbox`, `handle_event`,
`handle_peer_message`, `handle_peer_disconnected`, `peers`; the
Membership API (`join`, `join_many`, `leave`, `leave_many`,
`get_local_members`, `get_members`, `which_groups`); the Peer-broadcast
API (`enable_peer_broadcast`); the Subscriber API (`monitor_scope`,
`monitor`, `demonitor`); the Protocol codec re-exports (`PeerVersion`,
`GroupDelta`, `PeerMessage`, `decode_peer_message`); and `PgHostError`
-- all match the exported surface. The `encode_discover`,
`encode_local_data`, `encode_update` functions and `PeerVersion::OURS`
are crate-private (not re-exported from `lib.rs`), consistent with
the scope doc's note that `encode_local_data` is "crate-private". The
`pub mod error` declaration in `lib.rs` is absent (modules are private
`mod`s with selective `pub use`), which is the correct pattern per the
workspace simplicity discipline. Status `ready` is appropriate.

### erly-pg-host-blocking

No drifts found. The scope doc's declared surface -- `PgHost` type
alias, `handle_mailbox_event`, `handle_node_event`,
`enable_peer_broadcast` free functions, and re-exports of
`PgHostError`, `GroupDelta`, `PeerMessage`, `PeerVersion`,
`decode_peer_message` from `erly-pg-host-core` -- matches the exported
surface in `lib.rs`. DoD items are ticked. Status `ready` is
appropriate.

### erly-pg-host-tokio

No drifts found. The scope doc's declared surface -- `PgHost` type
alias, async `handle_mailbox_event`, `handle_node_event`,
`enable_peer_broadcast` free functions, and re-exports of
`PgHostError`, `GroupDelta`, `PeerMessage`, `PeerVersion`,
`decode_peer_message` -- matches the exported surface in `lib.rs`.
DoD items are ticked. Status `ready` is appropriate.

### erly-io-host-core

No drifts found. The scope doc's declared surface -- `IoHost<M, S>`
with `with_substrate`, `shutdown`, `pid`, `mailbox`, `handle_event`;
the `IoSink` trait; `IoRequest` enum with its four variants
(`PutChars`, `PutCharsFailed`, `Requests`, `Other`); and
`IoHostError<E>` with its `Substrate` and `AlreadyRegistered` variants
-- all match the exported surface in `lib.rs` and the underlying
modules. The `{requests, [...]}` batch decode and the 4-tuple BC MFA
form are both present in the code. Status `ready` is appropriate.

## Summary

- Crates clean: 7 (erly-dist-pool-blocking, erly-epmd-blocking,
  erly-epmd-tokio, erly-pg, erly-pg-host-core, erly-pg-host-blocking,
  erly-pg-host-tokio, erly-io-host-core)
  [correction: 8 clean]
- Crates with findings: 4 (erly-cluster-fanout, erly-dist-pool-tokio,
  erly-anchor, erly-epmd)
- Total findings: 9
  - blockers: 1 (Finding 1: `fan_out` signature mismatch in
    erly-cluster-fanout -- missing `timeout` arg + wrong closure bound)
  - drift: 6 (Findings 2, 4 [withdrawn below], 5, 7, 8, 9)
  - cosmetic: 2 (Findings 3, 6)

Corrected counts (Finding 4 withdrawn -- erly-dist-pool-tokio has no
undeclared surface items beyond the Status question in Finding 3):
  - blockers: 1
  - drift: 5 (Findings 2, 5, 7, 8, 9)
  - cosmetic: 2 (Findings 3, 6)
  - Total actionable: 8

**Finding 4 retracted.** After full inspection, erly-dist-pool-tokio's
exported surface matches the scope doc. Only the Status question
(Finding 3) stands.

Clean crate correction: erly-dist-pool-blocking, erly-epmd-blocking,
erly-epmd-tokio, erly-pg, erly-pg-host-core, erly-pg-host-blocking,
erly-pg-host-tokio, erly-io-host-core = 8 clean.

## Workspace-wide patterns observed

### `rpc_timeout` / `set_rpc_timeout` recurring gap
Batches 2, 3, and now batch 5 continue to surface this pattern.
`erly-pg-blocking` ships both accessors on `PgClient` but the scope
doc omits them. The pattern extends to `peer` and `close` methods and
the `with_adapter` test constructor on the pg-blocking client, none of
which appear in the "What this crate adds" section. A single sweep
across all phase-9.5 blocking client scope docs is the efficient fix.

### `nodes_connected_view` vs `nodes_view` split (erly-cluster-fanout)
A new method was added to fanout to use `erlang:nodes(connected)` for
topology queries (per the `feedback_partition_view_needs_nodes_connected`
memory entry), but the scope doc was not updated to reflect it. The
`partition_view` hidden-node caveat in the scope doc still claims
visible-only semantics, which is no longer accurate.

## Suggested next chunks

1. **Fix blocker: `fan_out` signature in erly-cluster-fanout (Finding
   1).** Update the scope doc's `fan_out` signature to add `timeout:
   Duration` and change the closure bound to `Fn + Send + Sync + Clone
   + 'static`. Also add `nodes_connected_view` to the surface block
   and update the `partition_view` hidden-node caveat to reflect that
   `nodes_connected` is now used. Single scope-doc edit, no code
   change.

2. **erly-dist-pool-tokio Status walk (Finding 3).** Walk the ADR-0005
   release-readiness checklist. All DoD items are either ticked or have
   explicit deferred-with-trigger classifications; the open checkboxes
   (stress test, benchmark, sibling-equivalence) are deferred items.
   If the checklist passes, flip Status to `ready (v0.1)` and sync the
   roadmap row.

3. **erly-anchor surface additions (Findings 5, 6, 7, 8).** Add
   `args_cleanup_anchor`, `args_update_anchor`, `MIN_COMPANION_VERSION`,
   `ActionFailure`, and reclassify `min_cleanup_timeout` as a free
   function (not an associated method) in the scope doc's Public
   surface block. Bundle as a single scope-doc-only edit.

4. **erly-epmd negotiate exports (Finding 9).** Add `OUR_DIST_HIGH`,
   `OUR_DIST_LOW`, and `best_version` to the Entry points section.
   Straightforward additive edit with the version-negotiation context
   already present in the scope doc.

5. **erly-pg-blocking surface additions (workspace-wide pattern).** Add
   `rpc_timeout`, `set_rpc_timeout`, `peer`, `close`, and document
   `with_adapter` (as `#[doc(hidden)]` test-only) in the "What this
   crate adds" section. Bundle with a workspace-wide sweep to close
   the `rpc_timeout` / `set_rpc_timeout` gap across all remaining
   phase-9.5 blocking and tokio client crates (erly-cprof-blocking,
   erly-eprof-blocking, erly-fprof-blocking, erly-global-blocking,
   etc.) not yet covered by batches 2-3.
