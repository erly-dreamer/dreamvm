# ADR 0022: Decouple message delivery from scheduler placement

## Status

**CURRENT STATUS (2026-08-14).** Process migration, steal controls, and the
serving opt-in described by the older amendments below are retired. The current
pinned fallback gives each PID generation one fixed scheduler owner. The
retained decision is the decoupled-delivery producer and directory law, which
routes sibling traffic to that owner and preserves publication-before-wake. A
future consuming owner-granted transfer must satisfy ADR 0043 before it can
change that fixed residence.

**AMENDED BY ADR 0043 (2026-08-08).** The retained decision is that delivery
addressing is independent of scheduler placement, a PID generation has one
stable cross-thread admission authority, publication precedes wake, and BEAM
per-sender-target ordering survives migration. ADR 0043 supersedes this ADR's
physical requirement that every same-owner delivery enter and drain one global
producer queue. BEAM does not order unrelated senders by wall clock. C3 may use
a direct scheduler-local resident path without draining unrelated remote
staging, while a consuming transfer fence preserves causally prior work from
the same sender-target lane across path changes. That path still requires
exclusive resident authority: if the target is runnable, the owner withdraws
its queue-membership token before minting `RunLease` and republishes at most one
token after mutation, or stages locally until dequeue. The current producer and
ingest behavior remains production reality until C3 lands.

**HISTORICAL LANDING RECORD (2026-07-01).** That implementation made
`steal_enabled` default on and retired its earlier placement-only bridge. It
landed the decoupled-delivery producer and `InboxDirectory` infrastructure.
The contemporary validation covered the mnesia contended transaction at S=2
and S=4, the workspace tests, the multi-node serving and LiveView acceptance,
and a measured compute-parallel scaling win from a flat curve to 2.3x at +S4.
The lab notebook is
`docs/perf/experiments/scheduler-decoupled-delivery.md`.

**SERVING POLICY AMENDMENT (2026-08-02).** The scheduler mechanism and compute
default remain available, but the stock serving daemon now leaves stealing
off. An exact 3,200-request Phoenix run fell from about 1,950 requests/second
with stealing off to 485 at +S2 and 118 at +S4 with stealing on. The runtime
observer attributed the added work to cross-home delivery, detach, and idle
probe paths; sharding the quiescence activity generation did not remove the
reversal. At that time, `DREAM_SERVING_STEAL=on` remained the explicit
correctness and diagnostic path while that policy was redesigned.

**ROOT-CAUSE CORRECTION (important: this ADR's Context/Decision analysis below was
WRONG about WHY steal-on wedged).** This ADR assumed the mnesia wedge was a
message-delivery REORDER across migration (the "two delivery paths reorder the
receiver's stream" story below) and built the decouple-delivery producer/directory
to fix it. A 2026-07-01 instrumentation campaign (zero-I/O save_ptr ring +
producer-staged peek, after an `eprintln` trace and `process_info` both hid the
Heisenbug) proved the wedge was TWO migration-COMPLETENESS bugs, NOT a reorder:
(1) a `receive ... after T` timer stranded on the origin scheduler's per-table
wheel across migration (fired there with the process gone, never re-armed on the
destination -> a parked `timer:sleep` hung forever); (2) a message dropped to a
migrated-away pid whose STATIC pure-home (`id % N`) still resolved to this scheduler,
so the local direct-push missed the absent process. Both are fixed (regression-
tested). The producer/directory was aimed at a non-existent reorder. BUT it is NOT
wasted: the `InboxDirectory` is now LOAD-BEARING as the authoritative live-residency
map the delivery-loss reroute consults. So the DECISION (decouple delivery; the
directory as the addressing layer) stands and shipped; only the WHY in the Context/
Decision below is superseded by the lab notebook's "ROOT CAUSE CORRECTION". Read the
lab notebook for the true cause.

Accepted (2026-06-30). Proposed (2026-06-29).

## Context

BEAM guarantees **per-sender-pair signal/message FIFO**: signals (messages,
link-EXIT, monitor-DOWN, ...) from process A to process B are delivered in send
order. This is a hard semantic: mnesia's locker/tm protocol, every gen_server,
and any order-sensitive process depend on it. It is BEAM-compat non-negotiable.

DREAM's `Inbox` (`crates/dreamvm-process/src/inbox.rs`) is ALREADY the correct
per-process structure: a single arrival-ordered queue holding messages + signals
(the unification of the old split mailbox/SignalQueue, with the seq_trace fold and
the high-priority kill lane). **The mailbox is not the problem.**

The problem is the DELIVERY TRANSPORT. Per ADR 0014, `ProcessTable` is
per-scheduler: scheduler A owns the `HashMap<ErlPid, Process>` for the processes
it runs. Because a send targeting a pid owned by scheduler B cannot reach B's
table under the `&mut self` single-owner constraint, cross-scheduler delivery is
mediated by a **per-scheduler MPSC inbox** (`routing.rs` /
`dreamvm-resources::cross_sched`): the sender resolves `home_scheduler(pid)`
(home-encoded-at-spawn + a `pid -> current_scheduler` migration override),
enqueues a `CrossSchedSignal` into the OWNING scheduler's inbox, and that
scheduler drains it into the process's `Inbox` at its next slot boundary.

This transport breaks per-pair FIFO across migration. When receiver P migrates
V->T mid-protocol, a sender that resolved P's old home enqueues into V's inbox (V
then forward-on-misses to T, draining late); a sender that resolved the new home
enqueues into T's inbox (draining early). Two delivery paths, draining at
different slot boundaries, reorder P's inbound messages. The `schedwake`
investigation (2026-06-29) proved this is the root cause of the mnesia
contended-transaction wedge under N>=2 (gating steal-on-idle migration to a no-op
-> deterministic 40/40; the cross-scheduler wakeup itself is correct and fires).
It is the ADR-0014 "After R6" deferred cross-table-migration FIFO gap (loom
harness #6).

The deeper clarity is that DREAM **conflated two orthogonal concerns**: delivery
ordering (a per-PROCESS property) and scheduling (a per-SCHEDULER property). The
per-scheduler-inbox transport ties them together, so moving the scheduling
concern (migration) corrupts the delivery concern (FIFO).

## Decision

Decouple message DELIVERY from scheduler PLACEMENT. Make the per-process `Inbox`
the single delivery point, reachable by any sender on any scheduler:

1. The `Inbox`'s producer end becomes a lock-free MPSC (multi-producer = senders
   on any scheduler; single-consumer = the owning scheduler). [A per-process lock
   held only during enqueue/drain (OTP's msgq-lock model) is the acceptable
   fallback if loom shows the lock-free variant is not worth the complexity;
   either way it is ONE ordered queue per process.]
2. The producer handle is addressable by pid WITHOUT `&mut` on the owning
   scheduler: extend the existing sharded pid-keyed override map (which already
   carries `pid -> current_scheduler`) to also carry an `Arc<InboxProducer>`, so
   the `&mut self` ProcessTable constraint no longer forces a per-scheduler-inbox
   detour.
3. A cross-scheduler send enqueues DIRECTLY into the receiver's `Inbox`, then
   pokes the receiver's CURRENT owning scheduler to wake it (reusing the
   `sched_inbox_notify` poke that already works, pinned by
   `crates/dreamvm-sched/tests/cross_sched_bare_receive_wakeup.rs`).
4. Migration moves the process between ProcessTables + updates the
   owning-scheduler pointer ONLY. The `Inbox` handle is stable; there is no
   forward-on-miss and no second delivery path. FIFO is preserved by construction
   (one ordered queue, one consumer).
5. The per-scheduler MPSC inbox survives only as an optional wakeup-batching
   transport, or is removed; it is no longer the message-ordering point.

This is the OTP-faithful shape (a process owns its message queue; scheduling is
separate) and makes work-stealing migration trivially correct: a stolen process
can be moved freely with zero protocol risk.

### Refinement (2026-07-01, from the B.2 -> B.3 implementation)

The B.2 build honoured points 1-3 (the producer, the directory, cross-scheduler
staging + a `Wake` hint) but SILENTLY DEVIATED from point 4's "no second delivery
path": it kept the pre-existing SAME-scheduler direct-push (`send_with_token` /
local `push_signal`) as a fast path, so at N>1 there were TWO delivery paths:
producer (cross-scheduler) and direct-push (same-scheduler). That reorders a
sender's stream when the sender or target migrates so a formerly-cross-scheduler
pair becomes co-resident mid-stream: the newer delivery direct-pushes while the
older one still sits un-ingested in the producer, and the next `ingest` folds the
older behind the newer. Flipping steal on with B.2 wedged the mnesia contended-txn
reproducer for exactly this reason. So point 4 is not merely aspirational: it is
CORRECTNESS-CRITICAL, and it applies to same-scheduler sends too. B.3 restores it.

The implementation subtleties this surfaced (the ADR's "trivially correct / by
construction" undersold them; recorded here so B.3 is built with eyes open):

- **Same-scheduler sends still go through the producer, but ingest
  SYNCHRONOUSLY.** A resident-target send stages into the producer then, because
  the sender IS the owning scheduler, ingests in-line (fold the producer into the
  deque before returning). One ordered queue, immediate visibility preserved. This
  is the concrete meaning of "no second delivery path" for the local case; it is
  NOT "everything pays a slot of latency."
- **The io_reply intercept forces the ingest to be TABLE-level, not a clean
  Inbox-level structural fix.** A cross-scheduler `{io_reply, Ref, Reply}` message
  must fill its `io_reply_waiters` trap slot (needs `&mut` table state), so the
  producer fold that runs it has to live on `ProcessTable`, and every local push
  (message AND signal) must route through that table-level ingest-before-push. The
  local signal-delivery sites (link/unlink/monitor/exit BIFs) hold a `&mut Process`
  borrow and so need restructuring to ingest before the `get_mut`.
- **Wakeup windows are real.** The `Wake` hint must reach the target's CURRENT
  home; the directory carries `pid -> (home, producer)` published synchronously at
  spawn/migration, and `install_migration` ingests the producer on arrival to close
  the in-flight-window (the message is safe in the stable producer either way).

None of this changes the decision; it sharpens "how." The point-4 single-path
invariant stands and is the thing B.3 must actually deliver.

## Consequences: size + risk

Bounded substrate change, NOT multi-quarter:

- The mailbox arrival-ordering logic (`Inbox`) is REUSED unchanged: the hard
  part (unified arrival order, seq_trace fold, high-prio kill) already exists.
  This is the key reason the change is contained.
- Concentrated in: the `Inbox` producer end (`dreamvm-process`), the
  cross-scheduler send path + `home_scheduler` resolution + migration
  (`dreamvm-sched` `routing.rs` / `migration.rs` / `run_loop` drain), and the
  pid-keyed addressing map.
- Removes code: forward-on-miss, the per-scheduler-inbox delivery drain, and the
  home-resolution-for-delivery (home stays only as a scheduling hint).
- Validation DoD (ADR-0014 loom DoD): the cross-scheduler MPSC FIFO loom harness
  (#1, already templated in `dreamvm-resources`) + the migration-FIFO loom
  harness (#6, the one this closes) + the full acceptance suite + the mnesia
  contended-txn reproducer un-ignored (must pass at S=2 AND S=4) + the
  bare-receive wakeup regression stays green.
- Risk: it is the hot send path, so per-message enqueue cost must not regress the
  single-scheduler / non-contended path (criterion A/B vs the per-scheduler-inbox
  path). A lock-free MPSC enqueue is a CAS; the per-scheduler inbox was also an
  MPSC, so per-message cost is comparable with one fewer hop (no scheduler-inbox
  drain). Expectation: neutral-to-faster on delivery, plus it unlocks safe
  stealing.

Estimate: a focused multi-day-to-~2-week substrate lane with the loom + acceptance
gate. Plausibly v0.6-able; if the lane proves larger once the send path is
mapped, it slips to early v0.7, but the bridge below holds v0.6 either way.

## Relationship to the v0.6 bridge

Until this lands, the mnesia wedge ships only if migration is disabled. The bridge
is placement-only via the `dreamvm-sched` `steal_enabled` gate: both migration
mechanisms (`try_steal_on_idle` pull + `try_push_rebalance` push) already check
`steal_enabled`, so defaulting it OFF (the scheduler-builder default in
`dreamvm-sched/src/lib.rs`) disables migration on EVERY path that shares it
(`dreamvm escript`/`run`/`-eval`/the daemon compute path). The serving daemon is
already N=1 by construction (the async-I/O hazard), so serving mnesia (the
headline use) is unaffected either way. It is a ZERO-DEBT stopgap: it builds
nothing this ADR must tear down (it flags off a feature), it matches the design's
own R6 "distribute by placement" posture, and it reverts to default-on when this
ADR lands.

IMPLEMENTATION NOTE: the bridge MUST live at the `dreamvm-sched` `steal_enabled`
default, NOT the `daemon_cmd` `set_steal_enabled` subcommand toggle: the wedge
surfaces on the `dreamvm escript`/compute path (verified 2026-06-29:
`dream_mnesia_contended_txn_multi_scheduler_matches_otp` runs via `dreamvm escript`,
which uses the builder default, so flipping only the daemon toggle leaves it
wedging 34/40). Cost: the lost parallel-compute steal-scaling is v0.7 perf
territory (dispatch-cliff-bound regardless of steal). Sequence: take the bridge
for v0.6 correctness now; land this ADR (build-in-v0.6 if the lane fits, else
early v0.7); re-enable migration when it lands.

## Alternatives rejected

- **Per-pair sequence numbers + receiver-side reorder buffer (TCP-like):**
  correct, but taxes EVERY message with a seqno + reorder check to fix a window
  that only exists during migration. Wrong cost/benefit.
- **Quiesce-before-migrate (per-process in-flight-send counter; migrate only at
  zero under a brief lock):** keeps the per-scheduler-inbox model but adds
  per-send accounting, and a hot, busy process (exactly what stealing wants to
  move) can essentially never migrate. Restricts the feature instead of fixing
  the model.
- **Keep the per-scheduler inbox; serialize through the old home until a
  quiescence barrier:** more complex than decoupling and still couples delivery
  to placement.

Decoupling fixes the model so migration is ALWAYS safe, rather than policing when
migration is allowed.

## References

- ADR 0014 (multi-scheduler runtime): this amends 0014's
  per-scheduler-inbox-AS-delivery-point decision; the inbox survives as a wakeup
  transport.
- `docs/design/scheduler/multi-scheduler-runtime.md`: the loom DoD (#1 inbox FIFO, #6
  migration FIFO) this satisfies.
- The `schedwake` investigation (2026-06-29): the wedge is migration-FIFO, not a
  wakeup gap; `crates/dreamvm-sched/tests/cross_sched_bare_receive_wakeup.rs`
  pins the working cross-scheduler wakeup.
