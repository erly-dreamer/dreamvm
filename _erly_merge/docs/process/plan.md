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

**No active *Now* item.** Pull the next item into *Now* from
`backlog.md` when work begins on it.

## Up next

Items in `backlog.md`, in priority order:

- **Audit batch 1 + batch 2 follow-on drifts (8 + 13 entries).**
  The two coherence-sweep findings files at
  `docs/process/audit-findings/scope-doc-vs-code-axis-1-2026-06.md`
  and `...-batch-2-2026-06.md` list remaining drifts after the
  blocker-fix sweep. Batch 1's 3 blockers + Findings 9-13 closed.
  Remaining batch 2 blockers: Finding 13
  (`erly-supervisor-host-blocking::start_dynamic_child` return-type
  mismatch) and Finding 17 (`erly-cluster::code` submodule shipped
  but scope doc says Out of domain -- needs a scope decision,
  not just a doc edit).
- **Axis-1 sweep continuation (~60 crates remaining).** Two batches
  of 12 done. The remaining workspace deserves the same pass.
- **`erly-cluster-mutate` v1 implementation.** Design landed
  resolving the four open questions (`docs/crates/erly-cluster-mutate.md`).
  Implementation pending; the design names five submodules
  (process / code / app / name / flag) plus supervisor wrappers.
  Pull when a consumer surfaces a concrete mutating-verb need.
- **`OtpClusterFixture` v2 enhancements (deferred).** v1 supports
  uniform N-node clusters (2..=5). Deferred until a consumer
  surfaces concrete need: `OtpClusterSpec::from_specs(Vec<OtpNodeSpec>)`
  for per-node specs, and lifting the size cap above 5.
- **Small followups (XS each, opportunistic):**
  - **`erly-supervisor` `significant` map key**: ChildSpec builder
    currently omits the OTP-24+ `significant => boolean()` flag;
    deferred with the `auto_shutdown` supervisor-flags pairing
    note. Earns its place if a consumer needs the matched pair.
  - **`erly-node-tokio` DoD + Performance-budget authorship.** The
    Status was flipped from `anticipated` to `in-progress` per the
    audit; the next gate to `ready (v0.1)` is authoring the missing
    DoD and Performance-budget sections per ADR-0005's release-
    readiness checklist.
  - **`erly-dist-pool-blocking` `DistConnection::poll` -> `select(2)`
    follow-up.** The pool's `WORKER_POLL_TIMEOUT = 100ms` is a
    documented workaround for `DistConnection::poll` using
    `set_read_timeout` rather than honouring the waker mid-poll.
    Switching the connection's poll to `select(2)` removes the
    100ms cmd-latency ceiling. Not gating; future hardening.

Three `MockAdapter` modes remain design-blocked per
`by-design.md`: mode 5 (`with_lifecycle_script`, needs a
`MockDistConnection` at the blocking tier), mode 7
(`with_handshake_cert`, TLS-tier verifier mock, not Adapter-tier),
and mode 8 (`with_panicking_handler`, needs a Node-tier
wrapper).

The Rust-OTP-service host fleet (`genserver` / `supervisor-host` /
`erly-app-control`, on `NodeSubstrate`) remains the post-v0.5 Rust-path work,
sequenced later in the wave plan.

## Last completed

**Pool-rebuild + audit + types-soundness wave (2026-06).** Three
parallel passes through the backlog. 26 commits total across
seven worktrees.

- **`erly-dist-pool-blocking` ADR 0030 Phase 2 (13 commits).**
  Thread-per-peer rebuild: `Pool<A: Adapter + Send>` with one
  worker thread per peer running a `select(2)` loop over adapter
  + wakeup pipe; crossbeam-channel cmd/event/reply channels.
  Public API redesigned -- `tick` / `get` / `get_or_connect`
  REMOVED; `with_peer<F, R>` / `fan_out<F, R>` / `poll_events` /
  `shutdown` added; `PeerDownReason::WorkerPanicked` variant
  added. `Pool::with_connector` takes `LocalCaller`. Consumers
  migrated: `erly-cluster-fanout::FleetSession` and
  `erly-cover-blocking::ClusterCoverSession`. Workspace-wide
  side effect: `MockAdapter` flipped from `Rc<RefCell>` to
  `Arc<Mutex>` for thread-per-peer use, swept across 27 test
  files. Three flaky-test fixes landed alongside: (1)
  `MockAdapter::poll` now honours `timeout` (was 100% CPU
  hot-spin under load); (2) waker `try_send` instead of blocking
  `send` (deadlock on full bounded channel during reconnect);
  (3) `reconnect_within_window` wait condition requires both
  `PeerDown` and a subsequent `PeerUp`. `WORKER_POLL_TIMEOUT =
  100ms` is the named workaround for
  `DistConnection::poll`'s `set_read_timeout`-vs-`select(2)`
  mismatch (queued as a follow-up). Pool flipped to
  `Status: ready (v0.1)` with scope doc + roadmap synced.
- **Scope-doc-vs-code coherence audit (2 commits, two batches).**
  Twelve crates each, foundation + protocol + node + harness in
  batch 1; TLS dist + supervisor/genserver capability triplets +
  supervisor-host triplet + erly-cluster in batch 2. Findings:
  14 + 15 drifts total. Batch 1 = 3 blockers, 8 drifts, 3
  cosmetics; batch 2 = 2 blockers, 10 drifts, 3 cosmetics.
- **Audit-blocker fixes (6 commits).** Batch 1's 3 blockers +
  Findings 9-13 closed: erly-node-blocking scope doc aligned
  (subscribe + connect return types, Ref vs Reference naming,
  9 missing Node methods, node_down_reason_term); erly-node-
  tokio Status flipped from `anticipated` -> `in-progress` (DoD
  + perf-budget authorship is the gate to `ready`); erly-etf /
  erly-erldist / erly-erldist-blocking / erly-rpc scope-doc
  drifts closed.
- **erly-types ImproperList soundness (2 commits).** New
  `pub struct ImproperListAtom { head, term }` with `pub(crate)
  fn new()` newtype encapsulating the raw BDD atom previously
  exposed as `AtomKind::ImproperList(Type, Type)`. Construction
  paths now structurally unreachable from outside the crate.
  External pattern-match site in `xtask/oracle/types_stdlib.rs`
  uses the new `head()` / `term()` accessors. Deferred entry in
  erly-types scope doc closed.
- **`erly-node-blocking::tests/unit.rs` Node::reply_gen_call
  integration test (1 commit).** Cross-crate `$gen_call` ->
  `reply_gen_call` -> `AliasSend` round-trip via two in-process
  TCP-connected nodes. Closes the harness-pilot follow-up
  cosmetic item.
- **`erly-cluster-mutate` design (2 commits).** The stub scope
  doc's four open questions resolved: curated five-submodule
  surface (process/code/app/name/flag) + supervisor wrappers;
  flat `ProcessFlag` enum covering all 10 documented variants
  with `error_handler` deferred; `start()` + `start_typed()`
  plus `ensure_started`/`ensure_started_typed`; authorization
  composed externally via `erly-authorization` wrapping. Scope
  doc rewritten to ADR-0005 shape; implementation pending.

**Prior chunks (detail in git log):**
2026-06 Consumer-migration + start_cluster v1 + Link-noproc
wave (start_cluster v1 / cover + tls realotp migrations / inbound
Link-to-dead-pid noproc fix on both nodes); OtpFixture extensions
wave (`with_companion_library` / `with_tls` / `with_coverage_support`
shipped, `start_cluster` design landed); Wave A+B+C+D 2026-06
(harness pilot follow-ups, weak-deferral code follow-on across
6 crates, MockAdapter mode 6 / mode 7 deferral, Wave-2 tokio
DoD walks for erldist-tokio / erldist-tls-tokio / rpc-tokio);
tokio sibling-tier readiness fleet (8 capability-tokio
flips); audit-followup waves #1 + #2 (typed-source widening,
Cancelled-tombstone leak removal, ADR 0004 amendment);
external-auditor round 2026-05-29..2026-06-03 (34 findings
across ~26 fix commits).

## Recent discoveries

Routed from the pool-rebuild + audit wave (2026-06):

- **`MockAdapter::poll` busy-spinning was the root cause of
  multiple flaky test failures under parallel load.** Three
  separate symptoms (lifecycle `fan_out_failed_peer_is_skipped`,
  cluster-fanout `reconnect_within_window_works_with_worker_rpc`,
  random timeout-bound stalls) all traced to a single root cause:
  `MockAdapter::poll` ignored its timeout parameter and returned
  immediately. Pool worker threads call `poll` in a tight loop;
  under thread-per-peer, workers spinning at 100% CPU caused
  scheduler starvation of sibling workers. Fix: `MockAdapter::poll`
  now sleeps `timeout` when no events ready. Two follow-on bugs
  (waker-channel deadlock on full bounded channel, test wait
  condition too loose) surfaced once the spin was removed. Worth a
  by-design.md entry if other mock impls in the workspace risk the
  same shape.

- **`DistConnection::poll` uses `set_read_timeout`, not `select(2)`
  -- waker is best-effort.** Documented and worked around with a
  100ms `WORKER_POLL_TIMEOUT` in `erly-dist-pool-blocking`. Real
  fix is to switch `DistConnection::poll` to `select(2)` over the
  socket + wakeup pipe; queued as a follow-up. Not gating but
  bounds command latency.

- **Periodic-audit axis-1 (scope-doc-vs-code) is genuinely
  productive.** Two batches of 12 crates each surfaced 29 drifts
  total (5 blockers, 18 drifts, 6 cosmetics). The blockers are
  doc-vs-code-API mismatches that would cause real consumer-side
  compile errors. `check-scope-docs` and `check-roadmap-status`
  xtask gates cover only error-tables + Status / roadmap-row
  coherence; the wider behavioural / surface-claim axis needs
  the periodic audit pass. ~60 crates remain to sweep.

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

- **First foundation crate to hit 1.0.** `erly-etf` is the confirmed leading
  candidate (exercised without surface gaps across phases 3, 6, and 7).
  Trigger: a consumer that wants the SemVer / Hyrum's Law contract ADR 0007
  names. Revisit when one appears. Workspace-level, not per-crate -- belongs
  here, not in a scope doc.
- **`erly-logger-events` shape.** Candidate phase-9 crate for parsing OTP
  `logger` event maps + SASL reports + legacy `error_logger` formats. Earns
  its place when the boundary is settled; add to the roadmap once the scope is
  named. Genuinely-undecided shape (which formats in one crate vs split
  per source); not yet routable to a scope doc because no scope doc exists.

Routed out this session (decided-where-they-belong, not undecided):
`LowLevelInstruction` consolidation lives in `erly-relup.md` (the "eventual
1.0 sweep" note); post-handshake `DistBlockingError` variant consolidation is
`erly-erldist-blocking.md` Open Q5; the dist-pool fan-out benchmark workload
is `erly-dist-pool-blocking.md` Open Q5; erldist oracle residual variance is
`erly-erldist.md` Open Q8 (already there; plan pointer dropped).
