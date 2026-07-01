# Decoupled-delivery implementation plan (ADR 0022)

Status: **LANDED + partly SUPERSEDED (2026-07-01).** The decouple-delivery build
(producer + `InboxDirectory` + the reroute) shipped and merged to main, and
`steal_enabled` is now default ON. But this plan's PREMISE -- that steal-on wedged
due to a delivery-FIFO REORDER across migration -- was WRONG: the actual defects
were two migration-completeness bugs (a stranded receive-after timer + a
migrated-away delivery loss), not a reorder (see ADR 0022's ROOT-CAUSE CORRECTION +
`docs/perf/experiments/scheduler-decoupled-delivery.md`). The infra this plan built
is NOT wasted -- the directory is load-bearing as the authoritative residency map
the delivery-loss reroute consults -- but the "B.3 single-delivery-path to kill the
reorder race" this plan sequences toward was NEVER the fix and was not built. Kept
for the HOW/HOW-BIG history of the shipped producer/directory mechanism.

Status (original): scoping estimate (2026-06-29). Decision pending Daniel's go.

This maps the current cross-scheduler send/delivery path against ADR 0022's
decision (decouple message DELIVERY from scheduler PLACEMENT) and estimates the
change precisely: file/function citations, rough line counts, perf + loom DoD,
and a verdict on build-in-v0.6 vs early-v0.7.

ADR 0022 is the authority on the WHY and the target shape; this doc is the HOW
and HOW-BIG. Read the ADR first.

## 1. The current model (how a cross-scheduler send flows today)

`ProcessTable` is per-scheduler (ADR 0014): scheduler A owns
`HashMap<ErlPid, Process>` for the processes it runs, reachable only under
`&mut self`. The per-process `Inbox` (`dreamvm-process/src/inbox.rs`) lives
BY VALUE inside `Process` (`process.rs:1494`, `pub inbox: Inbox`) and is a plain
single-threaded `VecDeque<InboxEntry>` -- it has no thread-safe producer end.
Because a sender on scheduler B cannot reach A's table, cross-scheduler delivery
is mediated by a per-scheduler MPSC inbox.

### The send path

`bif_send` / `op_send` funnel through `ProcessTable::deliver_send`
(`table.rs:1887`). Every local-node arm (bare `Pid`, registered name,
`{Name, Node}`, local alias `Ref`) resolves a concrete pid and calls the single
seam `deliver_to_local_pid_routed` (`table.rs:2105`):

1. `home_is_local(target)` (`table.rs:2247`) -- residency-first: `true` if the
   pid is physically in this table OR the home resolver `(outbox.home_of)(target)
   == outbox.home`. At N=1 (no outbox) always `true` for a local-node pid.
2. If NOT local: off-heap-detach the message (heap-independence across the
   thread hop -- `msg.copy_into(Arena::off_heap())`) and call
   `try_route_cross_sched(CrossSchedSignal::Send { target, msg })`
   (`table.rs:2373`), which enqueues onto the owning scheduler's inbox
   `outbox.senders[home].send(signal)` and pokes `outbox.wake_home(home)`.
3. If local: `send_with_token(&target, msg, token)` pushes straight into the
   resident `Process`'s `Inbox` and queues a `pending_wakeups` entry.

The transport is `Channel<CrossSchedSignal>` (`cross_sched.rs:784`) --
`Arc<Mutex<Vec<T>>>` split into a cloneable `Sender` (producers push) and a
single `Receiver` (the owning scheduler `drain()`s the whole buffer at a slot
boundary). The home resolver is `pid.id() % N` plus the sharded
`MigrationOverride` directory (`cross_sched.rs:686`, `pid -> home-index`,
empty-until-first-migration with an `is_empty()` atomic fast path).

### The drain side

The owning scheduler drains its inbox at each slot boundary into
`apply_cross_sched_signal` (`drain.rs:818`), which (a) runs forward-on-miss,
then (b) `apply_local_cross_sched_signal` (`drain.rs:929`). The deliverable arms
almost all reduce to "look up the resident `Process` under `&mut`, push into its
`Inbox`, queue a wakeup":

- `Send` -> `send_with_token` (`drain.rs:944`)
- `Link` / `Unlink` / `UnlinkAck` / `Monitor` (live) / `MonitorDown` / `Exit` /
  `GroupLeader` -> `proc.push_signal(Signal::X)` + `pending_wakeups`
  (`drain.rs:949-1112`)

### Where the reorder window opens (the FIFO break)

When receiver P migrates V->T mid-protocol:

- A sender that resolved P's OLD home (V) enqueues `Send` into V's inbox. V
  drains, sees `home_is_local(P)` is now `false` (the override published
  `P -> T`), and FORWARDS one hop: `try_route_cross_sched` re-enqueues onto T's
  inbox (`drain.rs:835-848`). This message arrives at T LATE (two slot
  boundaries: V's drain, then T's).
- A sender that resolved the NEW home (T, after the override published)
  enqueues `Send` directly into T's inbox. This arrives at T EARLY (one slot
  boundary).

Two delivery paths into T draining at different slot boundaries reorder P's
inbound stream. That is the ADR-0014 "after R6" migration-FIFO gap (loom #6),
root-caused by the schedwake investigation (2026-06-29) as the mnesia
contended-transaction wedge at N>=2. There is a second, narrower window the same
shape closes: the migration mailbox-strand (`pending_migration_arrivals`,
`drain.rs:865`, `is_inbound_migration_target`, `install_migration`'s buffer
flush at `drain.rs:1663`) -- a reply that resolves the new home before the
records arrive is buffered, not dropped; it exists ONLY because delivery is tied
to record residency.

## 2. The target model (ADR 0022) and the per-question estimate

Each process owns a stable producer end of its `Inbox`, addressable by pid via a
sharded directory without `&mut` on the owning scheduler. Senders enqueue
DIRECTLY into the receiver's `Inbox` and poke its CURRENT owning scheduler.
Migration moves run-queue membership + the owning-scheduler pointer ONLY.
Forward-on-miss and the per-scheduler-inbox-as-delivery-point are removed; FIFO
holds by construction (one ordered queue, one consumer).

### Q1. Can the `Inbox` producer become an MPSC addressable off `&mut`, without a large `ProcessTable` refactor? What changes in `Inbox` / `ProcessTable` / the pid->producer map?

Yes -- and the proven pieces already exist. The shape is OTP's outer/inner
message-queue split:

- **`Inbox` split (`inbox.rs`).** Introduce an OUTER producer queue (the
  thread-safe append end senders touch) and keep the existing `VecDeque` +
  `save_ptr` + `high_prio` as the private INNER consumer scan structure. The
  outer queue is the existing `Channel`/`MigrationOverride`-grade
  `Arc<Mutex<Vec<InboxEntry>>>` (the ADR's sanctioned "Arc<Mutex> first cut";
  a lock-free MPSC is a later swap behind the same boundary, gated on loom).
  The consumer gains one method -- `ingest()` -- that `mem::take`s the outer
  buffer and appends it to the inner deque tail BEFORE each receive scan. The
  high-priority kill lane routes at ingest (a `Signal::Exit{Kill}` goes to
  `high_prio`, everything else to the arrival deque tail). The in-place
  signal->message fold (`take_next_queued_signal` / `convert_signal_in_place`)
  and the `save_ptr` arithmetic operate on the inner deque AFTER ingest, so they
  are reused UNCHANGED. The term-detach that today happens in
  `Process::push_signal` moves to the producer push (the cross-thread sender's
  responsibility -- exactly what the `Send` path already does with
  `copy_into(off_heap)`). Est. ~200-300 lines + tests (the arrival-order +
  fold tests already exist and pin the inner behaviour).

- **`ProcessTable` (`table.rs`).** Add a sharded `pid -> Arc<InboxProducer>`
  directory, a near-exact mirror of `MigrationOverride` (`cross_sched.rs:686`)
  -- same shard-on-`pid.id()` layout, same `RwLock<HashMap>` shards. UNLIKE the
  override it holds an entry for EVERY live process (so any sender finds any
  receiver), so it is populated at spawn (`try_spawn_from`) and on
  `install_migrated`, scrubbed at exit. The producer handle is STABLE across
  migration (the Arc, and its directory entry, do not move; only the
  owning-scheduler pointer changes). The N=1 / same-scheduler send keeps the
  resident `&mut` fast path (`send_with_token`) and never consults the directory
  -- byte-identical. Est. ~150-250 lines + the directory module (mirror, ~120
  lines) + tests.

- **The pid->scheduler map.** `MigrationOverride` survives unchanged in ROLE but
  is reinterpreted: it is the owning-scheduler pointer the sender reads to know
  WHICH scheduler to poke after enqueue. It no longer gates delivery
  correctness (the producer is reached directly); it is a wake-routing hint, so
  a stale entry costs at most one park interval, never a reorder.

No large `ProcessTable` refactor: `processes: HashMap<ErlPid, Process>` and the
per-scheduler ownership model stay. The new shared state is one sharded
directory bolted alongside -- the cost the ADR-0014 amendment buys.

### Q2. Send-path change in `routing.rs` / the drain

- `deliver_to_local_pid_routed` (`table.rs:2119`): the cross-scheduler arm stops
  building a `CrossSchedSignal::Send` for the per-scheduler inbox. It looks up
  `Arc<InboxProducer>` in the directory, pushes the detached message
  (`producer.push_message`), then pokes the receiver's current owning scheduler
  via the SAME `wake_home`/`sched_inbox_notify` edge already installed
  (`table.rs:2399`, `scheduler_set.rs`). One fewer hop: no per-scheduler-inbox
  enqueue, no slot-boundary re-drain into the `Process`.
- The FIFO-sensitive SIGNAL sends (`Link`, `Unlink`, `UnlinkAck`, `Monitor`,
  `MonitorDown`, `Exit`, `GroupLeader`) reroute the same way: push a
  `Signal::X` (or `InboxEntry::Signal`) directly into the receiver's producer +
  poke. Their `apply_local_cross_sched_signal` arms (`drain.rs:949-1112`) are
  DELETED from the per-scheduler-inbox drain.
- The owning scheduler, before scanning a process's mailbox in its slot, calls
  `inbox.ingest()` to fold the producer's outer buffer into the inner deque.
  This is the one new consumer-side call on the receive hot path.

Est. ~250-400 lines changed/removed across `table.rs` + `drain.rs`.

### Q3. Migration: removed vs retained

- **Removed:** forward-on-miss (`apply_cross_sched_signal`'s guard,
  `drain.rs:819-849`), `is_forwardable_cross_sched`, the migration mailbox-strand
  machinery (`pending_migration_arrivals` field `lib.rs:552`,
  `is_inbound_migration_target` `drain.rs:900`, the buffer flush in
  `install_migration` `drain.rs:1663`), and the override-publish-for-delivery in
  `pack_and_route_migration` (`drain.rs:1574`; the `publish_override` plumbing
  collapses -- the directory entry/producer is stable, so there is nothing to
  republish for delivery). Est. ~150-250 lines removed.
- **Retained:** the run-queue membership move (`pack_task` / `pool.install_migrated`),
  the owning-scheduler pointer update (the reinterpreted override), the
  `Process` record move (`pack_for_migration` / `install_migrated`), the
  steal-cooldown + port/socket pin guards. The `Migrate` / `MigrateRequest`
  control signals STILL travel on the per-scheduler inbox (see Q-control below).

### Q-control. The per-scheduler inbox is demoted, not deleted

Of the 14 `CrossSchedSignal` variants, the 7+1 FIFO-sensitive process-delivery
ones move to the per-process producer. The remaining FIVE are control /
two-phase signals that are NOT per-sender-FIFO-ordered against messages and stay
on the per-scheduler inbox as the wakeup/control transport (exactly ADR 0022 (5)
"survives as an optional wakeup-batching transport"):

- `Migrate` / `MigrateRequest` -- migration control.
- `IntrospectRequest` / `IntrospectReply` -- two-phase process-info (parks onto
  `Process::pending_introspect` / fills a reply cell; not an inbox message).
- `CheckProcessCode` -- code-purge check.

Two variants are the named risk items (Q6):

- `Demonitor` (`drain.rs:1049`) is the ONE deliverable arm that does an IMMEDIATE
  `proc.monitors_in.remove(mref)` rather than an inbox push. In the decoupled
  model it must become a queued `Signal::Demonitor` applied by the owning
  scheduler at drain (this is MORE OTP-faithful -- demonitor is a signal in
  `erl_proc_sig_queue.c`). New `Signal` variant + drain handler; small but a
  real semantic touch (ordering of demonitor vs a racing DOWN).
- `Monitor` on a DEAD target (`drain.rs:992-1046`) relies on the owning
  scheduler observing the target's ABSENCE to synthesise the immediate `noproc`
  DOWN. With direct enqueue the sender observes absence as a MISSING directory
  entry (the producer is gone once the process exits + is scrubbed), and emits
  the `noproc` DOWN to the watcher itself. The directory's
  scrub-exactly-at-exit discipline is load-bearing for this -- it is the
  liveness oracle.

### Q4. Perf risk + the A/B

The hot send path swaps "per-scheduler-inbox MPSC enqueue (`Channel`
`Arc<Mutex<Vec>>` push) + slot-boundary re-drain into the `Process`" for
"per-process producer MPSC enqueue (same `Arc<Mutex<Vec>>` push) + one
`ingest()` at the consumer's next receive." Same CAS/lock class, ONE FEWER HOP.
New costs: (a) one sharded-directory lookup per genuine cross-scheduler send
(gated by non-residency, as today); (b) one unconditional sharded-directory
insert/remove per spawn/exit; (c) one `ingest()` (a `mem::take` of an empty
`Vec` in the common no-cross-traffic case) per receive scan.

A/B (criterion + the workload oracles):
- Single-scheduler / non-contended delivery throughput (must NOT regress -- the
  `ingest()` of an empty outer buffer is the only new cost on the N=1 path; the
  directory is never consulted there).
- Cross-scheduler ping-pong latency (expected NEUTRAL-to-FASTER: one fewer hop).
- Spawn/exit throughput (the new unconditional directory insert/remove -- the
  one place a regression could hide; measure `spawn_placement_*` + a spawn-storm).
- mnesia contended-txn at S=2 and S=4 (the correctness win; must match OTP).

### Q5. Loom DoD

- **Harness #1** (`loom_cross_sched_inbox.rs`): extend from "N producers ->
  per-scheduler `Channel`" to "N producer schedulers -> one per-process producer,
  one consumer that `ingest()`s then scans" -- the model must assert per-sender
  FIFO survives the outer->inner ingest AND that the `save_ptr` /
  signal->message in-place fold invariants hold when a signal arrives mid-scan.
  This is the harness that proves the Q6 riskiest unknown.
- **Harness #6** (`loom_migration.rs`): the migration-FIFO harness this ADR
  closes. Under the new model it is SIMPLER to prove -- the producer handle is
  stable, migration moves only the owning-scheduler pointer, so there is no
  second delivery path to interleave. The model asserts: a stream from a single
  sender into a producer whose consumer-scheduler changes mid-stream is drained
  in send order (one queue, one logical consumer at a time).
- Gate: both loom harnesses green under `--cfg loom`, the full acceptance suite,
  the mnesia contended-txn reproducer un-ignored at S=2 AND S=4, and
  `cross_sched_bare_receive_wakeup.rs` stays green.

### Q6. VERDICT

**Bounded multi-day v0.6 lane. Confidence: medium-high (~70%).**

Rough size: ~3-6 focused days for the build + loom + acceptance gate, ~800-1200
lines net touched (a meaningful fraction is DELETION -- forward-on-miss + the
mailbox-strand machinery). It fits v0.6 if the lane is taken as a dedicated
substrate task. The reasons it is contained, not a rewrite: the hard parts all
EXIST -- the arrival-ordered `Inbox` with the signal/message fold, the sharded
directory pattern (`MigrationOverride`), the `Arc<Mutex<Vec>>` MPSC (`Channel`),
the wake poke (`sched_inbox_notify`/`wake_home`), and the loom scaffolding. The
change is a re-plumb (producer split + direct enqueue + delete the second path),
not new mechanism.

**Riskiest unknown:** the outer->inner `ingest()` preserving the in-place
signal->message arrival fold + `save_ptr` selective-receive invariants under
CONCURRENT enqueue. Today messages and signals share ONE arrival-ordered deque
and the `save_ptr` arithmetic is tuned around in-place signal removal/conversion
(see `inbox.rs` + `signal-message-arrival-ordering.md`). Splitting the producer
out is correct ONLY if `ingest()` appends the outer buffer to the inner tail in
arrival order before each scan, AND a kill still preempts via `high_prio`. If a
surprise lurks, it is here -- which is exactly why loom harness #1 must be
extended to model it before the reroute lands. The `Demonitor`-as-queued-signal
conversion and the `Monitor`-dead-target directory-absence oracle are the two
named secondary risks; both are bounded and locally testable.

If the `ingest()`/fold interaction proves thornier than the existing fold tests
suggest (the only place I would expect days to slip), the lane slips to early
v0.7 -- but the `steal_enabled`-OFF bridge (ADR 0022, already landed in
`2fafa15a`) holds v0.6 correctness either way.

## 3. First increment

NONE taken in this lane, by design. The candidate "introduce the
`Arc<InboxProducer>` handle + the pid->producer addressing alongside the
existing path, not yet rerouting delivery" is NOT safely separable: a real
producer handle requires the `Inbox` outer/inner split (the producer must share
the receiver's queue storage), and that split -- with its `ingest()` and the
arrival-fold/`save_ptr` interaction -- IS the load-bearing, FIFO-sensitive core
change. Building a producer that writes to a buffer nobody ingests is dead code,
not a foundation. Per ADR 0022's risk posture and the lane brief ("if any step
risks breaking the FIFO/wakeup, STOP and report; a precise estimate IS the
win"), the increment is deferred to the real build, gated on Daniel's go. The
sharded `pid -> Arc<producer>` directory module (a `MigrationOverride` mirror)
is the lowest-risk FIRST brick of that build, but its exact entry shape depends
on the `Inbox`-split design, so it lands with the split, not ahead of it.
