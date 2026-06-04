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

- **Axis-1 sweep continuation (~48 crates remaining).** Three
  batches of 12 done. The remaining workspace deserves the same
  pass.
- **Batch 3 follow-on drifts (9 drifts + 3 cosmetics).** Findings
  at `docs/process/audit-findings/scope-doc-vs-code-axis-1-batch-3-2026-06.md`.
  Standouts: `erly-trace-tokio` Status `anticipated` despite full
  implementation (analogous to the recent erly-node-tokio walk);
  recurring `rpc_timeout` / `set_rpc_timeout` doc gap across the
  phase-9.5 client family (cross-cutting one-sweep candidate);
  `CoverError::Otp26ClauseDataNotSupported` / `CoverClientError::
  ActionCountOverflow` missing from error tables.
- **`erly-dist-pool-blocking` `DistConnection::poll` -> `select(2)`
  follow-up.** The pool's `WORKER_POLL_TIMEOUT = 100ms` is a
  documented workaround for `DistConnection::poll` using
  `set_read_timeout` rather than honouring the waker mid-poll.
  Switching the connection's poll to `select(2)` removes the
  100ms cmd-latency ceiling. Not gating; future hardening.
- **`OtpClusterFixture` v2 enhancements (deferred).** v1 supports
  uniform N-node clusters (2..=5). Deferred until a consumer
  surfaces concrete need: `OtpClusterSpec::from_specs(Vec<OtpNodeSpec>)`
  for per-node specs, and lifting the size cap above 5.
- **Small followups (XS each, opportunistic):**
  - **`erly-supervisor` `significant` map key**: ChildSpec builder
    currently omits the OTP-24+ `significant => boolean()` flag;
    deferred with the `auto_shutdown` supervisor-flags pairing
    note. Earns its place if a consumer needs the matched pair.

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

**Audit-fix + cluster-mutate v1 + node-tokio ready wave (2026-06).**
Four parallel chunks landed (12 commits).

- **`erly-cluster-mutate` v0.1 (2 commits, 17 files, 3540
  insertions).** Six submodules shipped: `process` (exit/2,3,
  suspend/1,2, resume), `code` (purge, soft_purge -- delegated
  to erly-code), `app` (start/1,2, ensure_started/1,2, stop),
  `name` (register/2, unregister/1), `flag` (process_flag/2 over
  10 documented variants + set_save_calls/3), `supervisor`
  (start/restart/terminate/delete_child -- delegated to
  erly-supervisor). `MutateSession<A>` exposes 19 verb methods.
  70 tests total (56 unit, 11 mock session, 3 realotp).
  `TermDescription` re-imported from erly-etf; `is_badrpc` on
  every `parse_*_reply`. Layer 6 entry added to xtask layer map.
  Status flipped to `ready (v0.1)`; roadmap synced. Scope
  decision beyond design doc: agent supplemented with the
  `supervisor` wrappers since they are cohesive with the rest
  of the mutating surface; design doc had not explicitly listed
  them but the curated framing accommodates.
- **Batch-2 audit fixes (6 commits).** All 15 drifts from
  batch 2 closed: erly-erldist-tls-blocking OCSP + in-memory
  PEM surface, erly-supervisor-blocking `start_child_typed` +
  rpc_timeout, erly-supervisor-tokio rpc_timeout, erly-
  supervisor-host-core surface additions, erly-supervisor-host-
  blocking `start_dynamic_child` return type alignment,
  erly-cluster `code` submodule recorded as in-domain (the
  scope-doc's "future erly-cluster-code sibling" deferral was
  invalidated; two thin delegated wrappers don't earn a sibling
  crate).
- **Axis-1 batch 3 sweep (1 commit).** Trace + instrument
  capability triplets, cover triplet, msacc/system-info/process-
  info blocking. 13 actionable findings (1 blocker, 9 drifts,
  3 cosmetics). Standout: `rpc_timeout` doc gap is workspace-
  wide across the phase-9.5 family.
- **erly-node-tokio DoD authorship + Status ready (v0.1) (2
  commits).** Added the ADR-0005-required DoD and Performance-
  budget sections, plus a missing `pub use
  erly_node_substrate::LinkTarget;` re-export the DoD walk
  surfaced. Status flipped to ready; roadmap synced.

**Prior chunks (detail in git log):**
2026-06 pool-rebuild + audit + types-soundness wave (erly-dist-
pool-blocking ADR 0030 Phase 2 thread-per-peer rebuild and
consumer migration / 24-crate axis-1 audit batches 1+2 / six
audit-blocker scope-doc fixes / erly-types ImproperListAtom
newtype encapsulation / erly-cluster-mutate design resolution /
Node::reply_gen_call integration test); 2026-06 Consumer-
migration + start_cluster v1 + Link-noproc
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

Routed from the audit-fix + cluster-mutate v1 + node-tokio-ready
wave (2026-06):

- **Phase-9.5 client `rpc_timeout` / `set_rpc_timeout` doc gap is
  workspace-wide.** Batch 3 audit surfaced this pattern across 3
  crates in the slice; likely affects every phase-9.5 `-blocking`
  / `-tokio` client crate. The accessors exist on the underlying
  `Rpc` wrapper that every client embeds. A single cross-crate
  sweep is cheaper than per-crate fixes -- candidate for a
  scripted scope-doc patch (or for the next batch's brief to
  pre-empt as a workspace pattern, not a per-crate drift).

- **Periodic-audit axis-1 yield per batch is consistent.** Three
  batches now: 14 + 15 + 13 actionable findings, with 3 + 2 + 1
  blockers per batch. Yield isn't tapering; the sweep is still
  worth doing across the ~48 remaining crates. Worth noting:
  blockers shrink batch-by-batch (3 -> 2 -> 1), drifts/cosmetics
  stay constant.

- **`Status: anticipated` with shipped src/ is a recurring miss.**
  Three batches found three different crates in this state
  (erly-node-tokio batch 1, recorded; erly-trace-tokio batch 3,
  queued). Each requires an ADR-0005 DoD walk + Status flip. The
  `check-roadmap-status` xtask flags Status-vs-roadmap-row
  divergence but not `anticipated`-with-non-stub-src; this
  pattern is the consistent candidate for a new xtask gate.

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
