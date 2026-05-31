# erly plan

The rolling plan: *Now* plus the immediately-next item, and the
forward-looking framing around them. Past items are pruned; the doc is
forward-looking and stays small because the loop reads it every session.

The **durable queue** -- decided-but-not-yet-done work behind *Now* --
lives in `backlog.md`, not here. **Per-crate engineering detail** lives in
each crate's `docs/crates/<name>.md` *Deferred* / *Out of scope* section.
This doc carries neither; it names the current work-unit and points at the
others.

Target: <=250 lines. A growing backlog is `backlog.md`'s problem (groomed
by the periodic audit), not a reason to bloat this doc.

See `loop.md` for how to update this file.

## Update protocol

- *Now* is **only** in-progress work plus the immediately-next
  item. Not a running history of the phase. Once a chunk reaches
  DoD, its narrative moves to *Last completed*.
- *Last completed* is **capped at one item** and overwritten
  on each chunk completion -- not appended to. The git log is
  the canonical history; this section is just the most-recent
  hand-off for an agent picking up cold.
- A "chunk" is the DoD-reaching unit, not the commit -- a
  buildout that ships across buildout + review-fix +
  status-flip commits is one chunk; replace *Last completed*
  when the chunk lands, not after each commit within it.
- Items move *into* *Now* from *Up next* when work begins.
- *Recent discoveries* gets distilled and emptied at each loop
  step. A non-empty discoveries section after a commit means the
  loop was not followed.
- *Eventually* mostly points at the roadmap; do not duplicate
  the roadmap here.
- Queued work behind *Now* goes to `backlog.md` (cross-cutting in
  full; per-crate as a one-line survey pointer whose detail lives in
  the crate's scope doc). It does NOT accumulate here. *Open
  questions* below is for genuinely-undecided items only -- decided
  -not-done is backlog.

## Now

**`global-host` tokio `-core` retrofit** (the next host-fleet item, per
`backlog.md`). The supervisor half just landed (see *Last completed*);
`erly-global-host-tokio` and `erly-net-kernel-host` remain as the still-concrete
tokio hosts. `global-host` is next in DREAM-pull order: extract
`erly-global-host-core` (sans-io, generic over `NodeSubstrate`), reduce the
blocking sibling to a thin bridge, and reconcile the tokio sibling (still
`with_node`-bound) up to parity. `net-kernel-host` is a stateless `NodeEvent`
classifier and sits behind a seam-extension-vs-ADR-0034-carve-out decision (see
`backlog.md`'s matrix entry); leave it last. Detail in `backlog.md` (host-fleet
item, "Still concrete `&Node` (need retrofit)").

## Up next

Items behind *Now*, all in `backlog.md`:

- **Status-accuracy + readiness fleet pass** (existing top-of-backlog item),
  including the three `erly-file-host-{core,blocking,tokio}` crates (`Status:
  anticipated`, awaiting the ADR-0005 readiness walk + deferred-oracle sign-off)
  and now the three `erly-pg-host-{core,blocking,tokio}` crates plus the three
  `erly-supervisor-host-{core,blocking,tokio}` crates (all shipped as `Status:
  ready candidate`, like the code-host / file-host `-core` family -- the
  deliberate `ready` flip happens here, coherently across the host fleet, not
  piecemeal). The newly-graduated `erly-node-substrate-conformance` shipped its
  scope doc `ready` (test-only infra, like `erly-otp-harness`), so it is NOT
  part of this pass.

The Rust-OTP-service host fleet (`genserver` / `supervisor-host` /
`erly-app-control`, on `NodeSubstrate`) remains the post-v0.5 Rust-path work,
sequenced later in the wave plan.

## Last completed

**`supervisor-host` tokio `-core` retrofit (initial + follow-ups) --
`erly-supervisor-host-core` extracted; both runtime crates are thin bridges;
tokio reaches blocking parity; five self-review follow-ups landed.** Core
`erly-supervisor-host-core` (layer 8, sans-io, generic over `NodeSubstrate`,
parameterized by mailbox type `M`) holds the full OTP-supervisor state
machine: restart strategies, intensity, `AutoShutdown` + `significant`
children, resumable shutdown, deferred retry, buffered selective-receive,
`SupervisorEvent` observability. **Closures live in the bridges, not in
core** (sync vs async closure shapes share no signature; `<S>`-method
generic rules out HRTB-typed storage of a tokio `NodeSubstrateGuard<'a>`
closure). Core exposes `validate_for_start` + `register_started_child` for
initial starts and `next_pending_start` / `spec_at` / `apply_start_result`
for the restart pump; bridges drain it. Both bridges are thin wrappers;
blocking adds the `Node`-specific `drive_pending` / `terminate_child` /
`handle_mailbox_event` synchronous-shutdown pump. Tokio rebuilt to full
parity: the `Shutdown` enum, `Modules`, `significant`, `AutoShutdown`,
`SupervisorEvent`, `PendingAwait`, `drive_retries`,
`request_terminate_child`, the **Killed-vs-Exit intercept** (by-design.md),
and `simple_one_for_one` shared-spec semantics.

Five follow-up fixes (separate commit): (1) `SimpleOneForOne` shared-spec
API redesign -- per-call spec was a real OTP divergence (dynamic child A's
restart silently used child B's most-recent closure); fixed with
`with_substrate_dynamic` / `with_node_dynamic` constructors that pin the
shared spec at construction, mirroring OTP's single `#child{}` record;
`start_dynamic_child` takes no spec arg. (2) `SupervisorTerminated { reason
}` error variant; both bridges surface it from `handle_mailbox_event` /
`drive_pending` on Killed / Closed instead of silently returning `Ok`. The
`drain_in_flight_on_death` helper loops `pending_await` -> synthesise DOWN
so a group-restart strategy's multi-child termination drains cleanly
(fresh-eyes review caught the infinite-loop blocker here for
`OneForAll`/`RestForOne` with a buffered sibling DOWN; regression test
`killed_during_one_for_all_group_restart_drains_cleanly` pins it). The
helper drives `core` directly (not through the bridge wrapper) so user
closures don't run on a dying supervisor. (3) Restored
`auto_shutdown_any_significant_triggers_on_significant_down` tokio test
using `node.terminate_local` (the OTP-correct "process returned from its
loop" primitive; the prior "missing primitive" framing in the scope doc
was wrong -- `terminate_local` was already public on the tokio Node).
(4) Defensive `ensure_idle` gate on `apply_start_result` (enforce framework
invariant rather than rely on the call-graph). (5) Minor cleanups: dropped
the unused-import const-hack in the tokio bridge; corrected the doc-loop
sketch to use `Ok/Err` (not `Some/None`) for `AsyncMailbox::recv`; fixed
the `apply_start_result` doc to say only `ChildRestarted` is emitted;
de-duplicated a double `to_core()` call.

Tests: core holds the cross-substrate suite (4 tests over `StubSubstrate`
exercising the closure-out protocol); blocking keeps its 36-test
strategies + 11-test events suites (passed unchanged through the bridge,
adapted only for the new `SimpleOneForOne` constructor); tokio gained a
focused 16-test suite for the async-specific paths plus the OneForAll
group-restart drain-on-death regression. Both fresh-eyes reviews clean.
All three crates flipped to `Status: ready candidate` (the `ready` flip
rides the host-fleet readiness pass). Preflight green.

## Recent discoveries

(empty -- prior discoveries routed to scope docs / by-design / git
log; see the *Update protocol* note above on the loop's expected
state for this section.)

## Eventually

Phases 7-11 of `docs/design/02-roadmap.md`. Detail there, not
here. Pull items into *Now* as they come into view.

## End state

`erly` is "as far as we want to take it" when the foundations
have proved solid through real use, the applications worth
building exist (cluster explorer, HCR safety, possibly more),
and the maintenance burden is sustainable. There is no formal
finish line; the maintainer declares done. Until then, the loop
runs.

## Open questions

Genuinely-undecided items only. Decided-but-not-done work is in
`backlog.md`; per-crate questions live in each crate's scope-doc *Open
questions* section.

- **Sibling-repo references in committed docs/rustdoc (POLICY CALL).** ~10
  `crates/*/src` rustdoc comments and ~11 `docs/` files (ADRs 0010/0011,
  design 01/02, several scope docs, by-design, companion) name sibling-repo
  crates as "(in rizer-tools)" -- `rizer-spec-diff`, `rizer-cover-report`,
  `rizer-hcr-safety` -- against `feedback_no_outside_repo_paths`, in public
  rustdoc that ships. The clearest instance
  (`erly-code-server-model::ModuleVersion`) is already reworded as the
  template. The rest needs a maintainer policy decision on SCOPE before a
  sweep: src rustdoc + scope docs are clear candidates to scrub; ADRs are
  arguably historical record and the design/architecture docs may
  intentionally describe the erly<->rizer ecosystem split. Do not blind-sweep
  -- it would erase deliberate ecosystem context.
- **First foundation crate to hit 1.0.** `erly-etf` is the confirmed leading
  candidate (exercised without surface gaps across phases 3, 6, and 7).
  Trigger: a consumer that wants the SemVer / Hyrum's Law contract ADR 0007
  names. Revisit when one appears.
- **Foundation-buildout open question.** `erly-dist-pool-blocking` parallel
  fan-out trigger (which workload makes the benchmark fair) is the only
  load-bearing one remaining. (`erly-node-blocking` Mode C concurrency is
  resolved per ADR 0023; `erly_companion` deployment is resolved via the
  bundled `.beam` matrix.)
- **`LowLevelInstruction` consolidation.** `erly-relup` defines a
  strict-subset enum; `erly-appup` defines a unified enum. Reconciliation
  earns its place when a downstream consumer confirms which representation
  consumers prefer.
- **Post-handshake `DistBlockingError` variant consolidation.** The
  `DistEvent::Closed` reason-payload half is done (ADR 0026). Collapsing the
  per-shape post-handshake variants (`PeerNotResponding`, `Read`, `Write`,
  `DecodeAfterHandshake`) was deliberately not done -- they carry typed
  sources and return outside the closure path. Revisit only if a consumer
  surfaces real friction from the variant count. (The blocking `-live` path
  still folds to a bare `NodeDown`; the async path threads the real
  `ClosedReason` -- revisit the blocking side if a consumer needs to branch on
  the reason inside a blocking `-live` call.)
- **`erly-logger-events` shape.** Candidate phase-9 crate for parsing OTP
  `logger` event maps + SASL reports + legacy `error_logger` formats. Earns
  its place when the boundary is settled; add to the roadmap once the scope is
  named.
- **erldist oracle residual variance in 4 scenarios.** A known deferred item;
  detail in `docs/crates/erly-erldist.md` Open Q8 and
  `crates/xtask/src/oracle/erldist_canon.rs`.
