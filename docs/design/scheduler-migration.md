# Cross-table process migration + work-stealing load balancing

**Status: M1 + M2 + M3 + M4 + M5 LANDED -- the migration series is COMPLETE.**
(M1: the handoff mechanism + override
directory + FIFO flush + forward-on-miss; M2: the steal-on-idle trigger + the
three anti-thrash guards + the wakeup poke; M3: spawn-placement re-homing -- a
freshly-spawned child whose pid-id home is a sibling is re-homed there over the
M1 handoff, the cheapest empty-state migration, WITHOUT publishing an override
because the destination is the child's pure-resolver home; M4: the deterministic
fairness oracle over a real `SchedulerSet` -- `fairness_balanced.beam` gates M2's
redistribution + no-starvation, `fairness_producer_consumer.beam` is the M5
gate; M5: the periodic push-rebalance -- on the balance cadence an over-full
scheduler proactively pushes its lower-priority tail toward its shortest sibling
over the M1 handoff in the PUSH direction, draining a backlog even when no
sibling ever idles to steal it. The multicore runtime now redistributes work
under imbalance via BOTH pull (steal-on-idle) AND push (periodic rebalance), AND
places spawn bursts coherently.) This is the architecture decision for DREAM's
*dynamic* load balancing -- moving a live process from one scheduler's
tables to another's so an idle core can pull work an over-loaded sibling
queued. R1-R6 landed the N-thread runtime
(`docs/design/multi-scheduler-runtime.md`, ADR 0014); R6 distributes
load by **placement only** (independent process trees seeded across the
N schedulers, home-by-pid-id). A process never moves between schedulers.
This doc decides the migration that the R3 `Stealer` seam was wired-but-
dormant for, and the steal/balance policy that drives it.

The companion ADR is `docs/decisions/0014-multi-scheduler-runtime.md`,
amended with the ownership decision below (the "After R6" deferral
becomes a committed mechanism). This doc is the full architecture +
roadmap.

## The problem in one paragraph

A work-stealing scheduler is only useful if an idle scheduler can *take*
work from a busy one. In DREAM a run-queue entry is just a `Pid` (an
`ErlPid` in a `crossbeam_deque::Worker`), but the data the entry refers
to -- the `Task<P>` carrying the interpreter state (`ProcessImpl`:
registers, call stack, IP, `fcalls`) in `Pool.tasks`, and the `Process`
carrying the lifecycle state (heap, mailbox, links, monitors, flags,
status) in `ProcessTable.processes` -- live **by value** in the victim
scheduler's owned, lock-free structures (ADR 0014). A thief that pops a
pid off the victim's `Stealer` holds an identifier to records it cannot
touch: they sit behind the victim's `&mut self`, on another OS thread.
So a coherent steal in DREAM is not a pointer swap (as it is in OTP); it
is a **physical cross-thread ownership transfer of two records**. This
doc decides how that transfer happens, when it fires, and how we prove
it does not starve or livelock.

## OTP authority: migration is a re-home, not a data copy

OTP's process control block (`Process`, `erl_process.h`) is a shared,
heap-allocated, reference-counted struct. Any scheduler can lock it and
mutate it. "Migration" between run queues is therefore a single atomic
compare-and-swap of one pointer field:

```c
/* erl_process.h:2702, erts_try_change_runq_proc */
new_rqint = (erts_aint_t) rq;            /* the thief's run queue   */
old_rqint = erts_atomic_read_nob(&p->run_queue);
while (1) {
    if (old_rqint & ERTS_RUNQ_BOUND_FLAG)  /* pinned: refuse to move  */
        return 0;
    act_rqint = erts_atomic_cmpxchg_nob(&p->run_queue, new_rqint, old_rqint);
    if (act_rqint == old_rqint) return !0; /* won the race: re-homed   */
    old_rqint = act_rqint;
}
```

The proc *memory never moves*. Only the `p->run_queue` pointer is
re-aimed at the thief's queue. `ERTS_RUNQ_BOUND_FLAG` is the pin: a
bound process refuses migration (the analogue of DREAM's port-pinning,
below). The steal itself (`try_steal_task_from_victim`,
`erl_process.c:4468`) walks the victim's per-priority list, calls
`erts_try_change_runq_proc` on each candidate, unlinks the won ones, and
splices them onto the thief's queue:

```c
/* erl_process.c:4528-4558 (condensed) */
max_processes_to_steal++;          /* steal at least one              */
max_processes_to_steal /= 2;       /* only HALF the victim's lane      */
max_processes_to_steal = MIN(max_processes_to_steal, 100); /* cap        */
while (proc && max_processes_to_steal) {
    if (erts_try_change_runq_proc(proc, rq)) {   /* re-home (atomic CAS) */
        unqueue_process_no_update_lengths(rpq, prev_proc, proc);
        /* splice proc onto the thief's stolen-list */
        --max_processes_to_steal;
    }
    proc = proc->next;
}
```

Two facts carry into DREAM's design unchanged:

1. **Steal half, capped.** OTP steals `ceil(victim_lane_len / 2)`,
   capped at 100, to balance the two queues in one pass without a long
   critical section. DREAM adopts the half-and-cap policy (M2).
2. **A pinned process is never migrated.** OTP's `ERTS_RUNQ_BOUND_FLAG`
   is DREAM's port-pin (ADR 0014 negative consequence: "Ports pinned to
   their owner's scheduler"). DREAM's migration eligibility test is the
   exact same role.

The one fact that does **not** carry: the re-home is a pointer CAS for
OTP because the proc is shared. DREAM's records are owned by value, so
DREAM must *move the records themselves*. That difference is the whole
design.

The periodic-rebalance pass (`check_balance`, `erl_process.c:4894`,
every `ERTS_RUNQ_CHECK_BALANCE_REDS_PER_SCHED = 2000 * CONTEXT_REDS`
reductions, `erl_process.c:63`) computes emigrate/immigrate masks per
priority across all run queues and *pushes* work toward balance, a
complement to *pull*-based steal-on-idle. DREAM defers the full
push-rebalance (M5 names its trigger); steal-on-idle is the primary
balancer, faithful to OTP's `try_steal_task` (`erl_process.c:4640`,
which a scheduler calls from `scheduler_wait` before parking).

## The ownership decision: move-via-inbox, not shared-structure

Two candidates, decided in favour of the first.

### (a) Move the records across the R2 inbox (DECIDED)

A migration is a new `CrossSchedSignal` variant carrying the *records
themselves*: the thief asks the victim to hand off a named process; the
victim, at its own slot boundary under its own `&mut`, removes the
`Process` from its `ProcessTable` and the `Task<P>` from its `Pool`,
packs them into a `MigrateHandoff` envelope, and enqueues that onto the
thief's inbox; the thief, at *its* slot boundary under *its* `&mut`,
unpacks and installs them into its own tables. The records travel by
value over the same MPSC `Channel` (`dreamvm-resources::cross_sched`)
the R2 cross-scheduler signal inbox already uses -- both `Process` and
`Task<P>`/`ProcessImpl` are already `Send` (they cross the thread
boundary today as fields of the `Send` `Scheduler`; no `Rc`/`RefCell`/
raw pointers anywhere in `dreamvm-process` or the interp's process
state). No lock is added to either table. The transfer is two
single-owner mutations connected by a FIFO channel -- structurally
identical to every other cross-scheduler effect (ADR 0014's keystone
rule: "you do not poke another scheduler's process; you send it a
signal"). The migration *is* a signal; its payload just happens to be
the process.

This is the **decided model**. It preserves ADR 0014's central
invariant verbatim: a `Process` lives in exactly one scheduler's table
at a time, every `&mut Process` runs on its owner, and cross-scheduler
effects are an enqueue onto the destination's inbox applied under that
destination's `&mut`. Migration adds no new concurrency *primitive* --
it reuses the inbox transport and the slot-boundary drain. The only new
thing is a heavier payload (a whole process instead of a message) and a
*request* direction (the thief asks; the victim supplies), which the
existing `IntrospectRequest` variant already proves the inbox can carry.

### (b) Re-home OTP-style by making processes shared (REJECTED)

The OTP-faithful-looking alternative is to change the ownership model so
`Process` and `Task` live in a shared structure (e.g.
`DashMap<ErlPid, Mutex<Process>>`) that every scheduler borrows, and a
migration becomes a cheap re-home of a "which scheduler runs this" tag
(DREAM's `p->run_queue` analogue). Rejected, on the same grounds ADR
0014 rejected option (b) for the runtime itself:

- It re-introduces the per-process lock OTP keeps *off* the hot path.
  OTP's `Process` is shared but the *running scheduler* holds the main
  lock for the entire slot; the lock-free-per-scheduler table is the
  whole point of ADR 0014's decision ("per-scheduler state stays lock-
  free, mirroring `ErtsSchedulerData`"). A shared process map would put
  a lock (or an `Arc<Mutex>` per process) on every `get_mut` the
  interpreter does per instruction -- the hottest path in the VM.
- It contradicts the landed R1-R6 architecture. Every seam built (the
  by-value `ProcessTable`, the `home_is_local` predicate, the
  `try_route_cross_sched` outbox, the slot-boundary inbox drain) assumes
  records are owned, not shared. Switching to shared ownership would
  un-land R6, not extend it.
- The cost it "saves" is illusory at DREAM's migration *frequency*.
  Migration is a rare event (steal-on-idle fires when a scheduler would
  otherwise park; periodic rebalance every ~8M reductions). Paying a
  one-time record move on a rare event is far cheaper than paying a
  per-instruction lock on the common case to make that rare event a
  pointer swap. OTP shares the proc because OTP's *signal delivery* also
  needs cross-scheduler proc access; DREAM routes signals through the
  inbox precisely so it does *not* need shared proc access. Adopting (b)
  for migration alone would re-pay a cost the inbox already eliminated.

The move-via-inbox model is therefore not a compromise forced by the
by-value tables -- it is the *correct* expression of ADR 0014's signal
model for a payload that happens to be a process. DREAM's records being
owned-by-value is the reason the rest of the VM is lock-free; migration
pays the move so the interpreter never pays a lock.

### ADR-0014 reconciliation

ADR 0014's "Decision" point 2 ("Run queues + work-stealing") already
names steal-on-idle the primary balancer and the R3 `Stealer` the seam;
its "Negative / risks accepted" already records that cross-table
migration is the deferred follow-on. This design *discharges* that
deferral. The reconciliation is additive, not a reversal:

- ADR 0014 point 3 ("Cross-scheduler delivery") says cross-scheduler
  effects route through the per-scheduler inbox applied under the
  owner's `&mut`. **Migration is one more such effect.** The
  `MigrateHandoff` variant extends `CrossSchedSignal`; the drain extends
  `apply_cross_sched_signal`. No new transport.
- ADR 0014 point 3 also says routing uses "a home-id encoded at spawn
  (lock-free fast path), with a sharded override consulted only after
  migration." R6 shipped the home-by-pid-id resolver (`pid.id() % N`)
  and **explicitly did not ship the override** because nothing migrated.
  This design ships the override: a migrated process's home changes from
  `pid.id() % N` to its new owner, so the resolver must consult a
  post-migration directory. That directory is the load-bearing new piece
  (M1), and it is exactly the "sharded override" ADR 0014 reserved.
- ADR 0014's invariant #2 ("Per-sender FIFO message order, including
  across migration (the pre-migration flush). Loom-proven.") names the
  one ordering hazard migration introduces. This design makes the flush
  concrete (M1) and adds its loom harness (#6, which R6 deferred with the
  note "there is no migration-flush code path to model yet").

The ADR amendment records the move-via-inbox decision + the override
directory as the discharge of the "After R6" deferral. It does not
change any landed decision; it fills the one reserved seam.

## The handoff protocol (M1)

A migration moves one process `P` from victim scheduler `V` to thief
scheduler `T`. It is a three-phase exchange over two slot boundaries,
each phase a single-owner mutation:

```
  T (idle, run queue empty)            V (busy, long run queue)
  --------------------------           ------------------------
  1. probe V's Stealer; pop pid P      (running its own slots)
  2. enqueue MigrateRequest{P, to: T}  ----inbox---->
     onto V's inbox; notify V
                                       3. drain inbox at slot entry:
                                          - if P not local / pinned /
                                            in-slot: reply Declined
                                          - else: remove Task<P> from Pool,
                                            remove Process from table,
                                            FLUSH P's pending cross-sched
                                            sends, pack MigrateHandoff
                                          - enqueue MigrateHandoff{P, records}
              <----inbox----              onto T's inbox; notify T
                                          - publish P -> T in the override
                                            directory (so sends now route
                                            to T)
  4. drain inbox at slot entry:
     - install Process into table,
       Task<P> into Pool
     - enqueue P on local run queue
     - (override already points T)
```

### Why the thief *requests* rather than *takes*

The `crossbeam_deque::Stealer` can atomically pop a pid off the victim's
run queue without the victim's involvement -- but that only moves the
*scheduling token*, not the records. If the thief popped the pid and the
victim kept the records, the pid would be runnable on `T` while its
`Process`/`Task` still lived on `V`: `T` could not run it (no task in
`T.pool`), and `V` would never run it again (the pid left `V`'s queue).
A lost process. So the `Stealer` pop is used **only as the candidate
selector** (a lock-free "who could I steal" probe); the actual transfer
is the request/handoff exchange, because only the victim can lawfully
remove the records from its own `&mut` tables.

This splits the OTP single-CAS migration into two halves that DREAM must
keep separate: *selection* (lock-free, the `Stealer`) and *transfer*
(owner-serialized, the inbox). OTP fuses them because its records are
shared; DREAM cannot, because its records are owned. The thief's
`Stealer::steal` is consulted to *pick* `P`, then **the popped pid is
discarded** -- the thief does not install anything from the steal; it
sends a request and waits for the authoritative handoff. (An alternative
where the `Stealer` pop is authoritative and the victim is merely told
"you no longer own P" was rejected: it races the victim selecting `P`
for its own next slot, and leaves a window where `P` is in neither
table.)

### What travels in the handoff

`MigrateHandoff` carries the two owned records plus the routing fact:

- `process: Box<Process>` -- the full lifecycle record (heap, mailbox,
  links, monitors, flags, status, every `pending_*` field). Boxed so the
  `CrossSchedSignal` enum stays small (the common variants are pid-sized;
  one heavy variant behind a `Box` keeps the inbox cheap to move, the
  same discipline the doc already applies to `Term` payloads).
- `task: Box<MigratableTask>` -- the execution record. `Task<P>` is
  generic over the scheduling policy `P`; at v0.6 only
  `Task<LatencyPolicy>` exists, so the handoff carries the concrete
  interp state (`ProcessImpl<LatencyPolicy>` + module `Arc` + entry atom
  + priority). The module is an `Arc<DreamModule>` -- shared code, so the
  handoff clones the `Arc` (cheap; code is immutable and globally shared,
  the `Arc<DreamModule>` is OTP's absolute-code-pointer analogue), not
  the module bytes.
- `runnable: bool` -- whether `P` was on `V`'s run queue (steal only ever
  migrates runnable processes; a parked/`Waiting` or `TrapWaiting`
  process is never stolen, see "What is eligible" below). `T` enqueues
  iff `runnable`.

`MigrateHandoff` lives in `dreamvm-resources::cross_sched` like the rest
of the `CrossSchedSignal` surface, **but** `Process`/`Task` are layer-6/
layer-7 types that `dreamvm-resources` (layer 5) cannot name. The
envelope is therefore generic over an opaque boxed payload the layer-5
transport moves without inspecting: `CrossSchedSignal::Migrate(Box<dyn
MigrationPayload + Send>)`, where `MigrationPayload` is a marker trait
defined in `dreamvm-resources` and implemented by the concrete
`MigratableProcess` struct in `dreamvm-sched`/`dreamvm-process` (which
owns the `Process` + `Task`). The transport carries the trait object;
the drain in `dreamvm-sched` downcasts it back. This mirrors how the
inbox already carries raw `Term` payloads it does not interpret -- the
records are opaque cargo to the channel, materialised only at the
owner's drain. (If the `dyn`-dispatch downcast proves a measurable cost,
an alternative is a dedicated migration channel separate from the signal
inbox, typed concretely in `dreamvm-sched`; the `dyn` route is preferred
first because it reuses the one notify/drain seam. M1 measures.)

### What follows the process (mailbox / signals / monitors / links)

Everything, because everything lives *in* the `Process` record that
moves:

- **Mailbox.** `Process.mailbox` (a `dreamvm_mailbox::Mailbox`) moves
  with the record. Messages already delivered are in the mailbox and
  travel intact, in order. The hazard is messages *in flight* -- see
  the FIFO flush below.
- **Signal queue.** `Process.signal_queue` moves with the record. Any
  signal already applied is in it; any signal still in `V`'s inbox
  targeting `P` is drained-and-applied *before* `V` packs `P` (the drain
  runs at slot entry, the migration handoff is built in the same drain
  pass after the inbox is emptied), so no signal is left behind on `V`.
- **Monitors / links.** `Process.links`, `monitors_in`, `monitors_out`
  move with the record. These are *identity* sets (pids/refs), not
  pointers into `V`'s table, so they are valid verbatim on `T`. A
  monitor `M` watching `P`: `M`'s `monitors_out` still names `P` by pid;
  when `P` later exits on `T`, the DOWN routes to `M` by pid through the
  normal cross-scheduler `MonitorDown` path -- the override directory
  ensures the DOWN reaches `M` wherever `M` now lives. No monitor/link
  needs rewriting at migration time; identity is location-independent.
- **Pending introspect / trap.** A `TrapWaiting` process is **not
  eligible** for migration (it is parked, not runnable; its trap future
  was `handle.spawn`ed and only `V` polls it -- ADR 0014 invariant #5:
  "Trap futures never cross schedulers"). The steal candidate set is
  drawn from the *run queue*, which never contains a `TrapWaiting` pid,
  so this is enforced by construction. Likewise a process with a parked
  `pending_introspect` request is mid-request; it stays put until served
  (eligibility check, below).

### The FIFO flush (the one ordering hazard)

ADR 0014 invariant #2 and `multi-scheduler-runtime.md`'s "FIFO ordering
invariant" name the hazard precisely: a sender `S` sends to receiver `R`,
then `S` migrates and sends to `R` again -- the two messages travel
different inbox channels (S-on-V -> R, then S-on-T -> R) and could
reorder. The resolution is **flush S's pending cross-scheduler sends to
each distinct target before S migrates.** Concretely:

DREAM's cross-scheduler sends are not buffered on the sender process --
`try_route_cross_sched` enqueues directly onto the target's inbox
channel synchronously during the sender's slot (`route_send`'s non-self
arm). So by the time `S`'s slot *ends*, every cross-scheduler send `S`
issued this slot is already on the target inboxes; there is no per-sender
outbound buffer to flush. The flush therefore reduces to an **ordering
discipline at the victim drain**: `V` applies its full inbound inbox
(including any signals *to* `P`) before it packs `P`, and `V` does not
pack `P` mid-slot -- only at a slot boundary, after `S = P` has finished
running and all its synchronous sends have already landed. The two-sends
hazard (S=P sends to R on V, migrates, sends to R on T) cannot reorder
because:

1. `P`'s first send (on `V`) lands on `R`'s inbox synchronously during
   `P`'s slot on `V`.
2. `P` migrates *between slots* (it is packed at a slot boundary, after
   its slot completed).
3. `P`'s second send (on `T`) lands on `R`'s inbox during `P`'s slot on
   `T`, which is strictly later in wall-clock and strictly later in `R`'s
   inbox FIFO (`R` drains its inbox in arrival order).

Because both sends go through `R`'s *single* inbox channel (the channel
is keyed by *receiver* home, not sender), and the second is enqueued
strictly after the first, `R` observes them in send order. The flush is
thus a *scheduling-boundary invariant* ("a process is only ever packed
between slots, never mid-slot") rather than an explicit buffer drain --
but it is the same guarantee ADR 0014 named, made concrete, and M1's
loom harness #6 models it directly (two sends from a migrating sender to
one receiver, assert FIFO at the receiver across every interleaving of
the migration handoff vs the sends).

The subtle case the harness must also cover: a *third party* `Q` (not
`P`) sends to `P` while `P` is migrating. `Q`'s send routes by `P`'s
home. If `Q` routes by the *old* home (`V`) after `V` already packed `P`
and removed it, the signal lands on `V`'s inbox with no local `P` --
**dropped or mis-delivered.** Resolution: the override directory is
published by `V` *in the same drain pass* that packs `P`, before `V`
releases its `&mut`; and `V`'s inbox drain, on finding a signal for a
pid it no longer owns (P just left), *re-routes* it via
`try_route_cross_sched` to `P`'s new home rather than dropping it. So a
signal that races the migration is forwarded one hop (V -> T), preserving
delivery. This forward-on-miss is the migration analogue of OTP's
proxy-process mechanism (`erl_process.c:6460`, a proxy left in the old
run queue forwards to the migrated proc); DREAM's override directory +
forward-on-miss is the same idea without a standing proxy object. The
forward is itself FIFO-safe: it preserves arrival order onto `T`'s
inbox.

### The override directory (M1)

The home resolver R6 installed is `pid.id() % N` -- a pure function, no
state. Migration breaks its premise: a migrated `P` no longer lives where
`pid.id() % N` says. The fix is a **sharded override map** consulted
*after* the pure resolver, exactly the "sharded override" ADR 0014
reserved:

```
home_of(pid) = override.get(pid).unwrap_or_else(|| pid.id() % N)
```

The override is a `dreamvm-resources`-level sharded concurrent map
(`Vec<RwLock<HashMap<ErlPid, usize>>>` indexed by `pid.id() % SHARDS`, or
`dashmap` if the dep is already pulled -- M1 picks the lighter; the
sharded-`RwLock` is preferred to avoid a new dep, mirroring the
`Channel`'s hand-rolled `Arc<Mutex<Vec>>` choice). It is empty until the
first migration, so the common case (no migration, R6's named workloads)
pays one `is_empty()`-guarded read on the fast path and stays
effectively the pure-function resolver. Writes happen only at migration
(`V` publishes `P -> T` when packing). The map is `Arc`-shared across all
schedulers via `Environment` (the one place N schedulers coordinate),
installed alongside the scheduler-count and halt cell.

**Entry lifecycle.** An override entry is created on migration and
*removed on process exit* (the owning scheduler scrubs it in the exit
path, the same place it removes the `Process` from its table). It is
never removed on a *second* migration -- it is overwritten (P migrates
V->T then T->U: the entry goes T then U). The map's size is bounded by
the count of currently-migrated-live processes, not total migrations.

## The steal / balance policy (M2, M3)

### Steal-on-idle (M2, primary)

The trigger is the `None` arm of `pool.dequeue()` in `run_one` (the slot
prologue, `run_loop/mod.rs:291-308`): a scheduler with an empty run
queue, before returning `Drained` and parking, attempts a steal. The
policy mirrors OTP's `try_steal_task`:

1. **Probe order.** Probe siblings round-robin starting from a
   randomised offset (`scheduler_id`-seeded, advanced per probe), so N
   idle schedulers do not all hammer scheduler 0. Stop at the first
   sibling with stealable work. (OTP's `try_steal_task` walks the
   victim list similarly; the randomised start avoids the thundering-herd
   ADR 0014's "wakeup_other" note also flags.)
2. **What to steal.** Prefer the victim's **lower-priority** lane first
   (`normal` before `high` before `max`), so the victim keeps its urgent
   work -- the documented policy `StealHandles` already structures the
   per-lane `Stealer`s for (`queue.rs:95-98`). This is *opposite* to
   dequeue order (a scheduler runs its own `max` first) and deliberate:
   you take a busy sibling's *background* work, not the foreground work
   it is about to run.
3. **How much.** Steal `ceil(victim_lane_len / 2)`, capped at a small
   batch (OTP caps at 100; DREAM caps lower first -- a batch of up to
   `STEAL_BATCH_CAP`, tuned at M2, starting at the OTP-like half but
   capped to keep the migration handoff -- N record moves -- bounded).
   **But:** each stolen pid is a *separate handoff request* (the victim
   must remove each record under its `&mut`), so a "batch steal" is a
   batch of `MigrateRequest`s, and the victim packs all granted ones in
   one drain pass into one `MigrateHandoff` carrying a `Vec` of records.
   Half-and-cap keeps both the victim's pack cost and the inbox payload
   bounded.
4. **Eligibility.** The victim grants a request only for a pid that is
   (a) still local to it, (b) currently *runnable* (in its run queue, not
   parked/`TrapWaiting`/in-slot), and (c) **not pinned**. Pinning at
   v0.6: a process that owns a port is pinned to its scheduler (ADR 0014:
   "Ports pinned to their owner's scheduler ... A port-heavy process
   cannot be stolen"), the direct analogue of OTP's
   `ERTS_RUNQ_BOUND_FLAG`. The eligibility test is a method on `Process`
   (`is_migratable()`: not pinned by a port, not mid-trap, not the AC/
   system process). A declined request gets a `MigrateDeclined` reply (or
   is silently dropped and the thief simply re-probes -- M2 picks; silent
   re-probe is simpler and the thief is going to park anyway).

After a successful steal the thief does **not** immediately run the
stolen process this slot -- it installs the records at its *next* slot's
drain and runs them the slot after, because the handoff is a slot-
boundary exchange. The latency is one round-trip (thief requests, victim
grants next slot, thief installs the slot after). For an idle scheduler
about to park, a two-slot latency to acquire work is negligible and far
cheaper than the alternative (a synchronous cross-thread lock dance).

### Anti-thrash / anti-starvation guards (M2)

A naive steal-on-idle can ping-pong a process between two schedulers that
alternately go idle (steal, the victim goes idle and steals it back).
OTP avoids this with the balance-check cadence and the bound flag; DREAM
adds three bounded guards:

1. **Minimum victim backlog.** A scheduler only grants a steal if its run
   queue length exceeds a low watermark (`STEAL_MIN_VICTIM_LEN`, e.g. 2):
   a scheduler with one runnable process keeps it. This prevents stealing
   the *last* process off a barely-busy sibling, the classic ping-pong
   seed.
2. **Steal cooldown per process.** A freshly-migrated process carries a
   `migrated_at_slot` stamp; it is not re-stealable for a short window
   (`STEAL_COOLDOWN_SLOTS`). This breaks the A-steals-from-B-then-B-
   steals-back loop: the just-moved process is pinned-by-recency for a
   few slots, long enough to make progress on its new home. (OTP's
   analogue is implicit in the balance cadence; DREAM makes it explicit
   because pull-only stealing has no global rebalance pass to dampen it
   at v0.6.)
3. **Bounded probe budget.** An idle scheduler probes at most `N-1`
   siblings once per park attempt, then parks (with the existing bounded
   10ms timeout). It does not spin re-probing. A missed steal costs one
   park interval, never a hang -- the same "latency optimisation, not
   correctness requirement" posture ADR 0014 takes for the wakeup poke.

### Periodic push-rebalance (M5, deferred-with-trigger)

OTP's `check_balance` (`erl_process.c:4894`) is a periodic *push*: every
`2000 * CONTEXT_REDS` reductions a scheduler computes migration paths
across all run queues and pushes work from long queues toward short ones,
catching the slow-producer/fast-consumer topology that pull-based
stealing misses (the consumers never go idle, so they never steal; the
producer's queue grows unbounded). DREAM **defers** the full
push-rebalance and ships steal-on-idle first, exactly as
`multi-scheduler-runtime.md` scoped it. The trigger to build M5 is the
fairness oracle (M4) demonstrating that a slow-producer/fast-consumer
fixture starves under steal-only. M5, when built, is a *light* push: on
the balance-check cadence, a scheduler whose queue depth exceeds the
running average by a threshold pushes its tail (lowest-priority, oldest)
toward the shortest sibling via the *same* `MigrateHandoff` mechanism --
push reuses the M1 transport, only the *initiator* and *direction*
differ (the over-full scheduler initiates, rather than the idle one).
This is why M1 (the handoff) is the foundation: both steal (pull) and
rebalance (push) are the same record-move, triggered differently.

## The fairness oracle (M4)

The gate ADR 0014 and `multi-scheduler-runtime.md` both named ("a
fairness oracle shows steal-on-idle starves a slow-producer/fast-
consumer topology"). It must be a **deterministic** test that proves
work redistributes without starvation or livelock -- not a flaky timing
benchmark. Design:

### What it asserts

Three properties, each a hard assertion, none timing-dependent:

1. **Redistribution (liveness).** Given an imbalanced seeding -- all `M`
   runnable processes spawned onto scheduler 0, schedulers `1..N` idle --
   after a bounded number of scheduler slots, every scheduler has run at
   least one of the `M` processes. Asserted by per-process "which
   scheduler ran me last" stamps: the set of distinct schedulers that
   executed at least one process is `{0, 1, ..., N-1}`. Proves
   steal-on-idle actually moved work off scheduler 0.
2. **No starvation (fairness bound).** Every one of the `M` processes
   makes progress (its reduction count strictly increases) within a
   bounded slot window. No process is stuck un-run while others advance.
   Asserted by sampling each process's `reductions` at two checkpoints
   and requiring all `M` advanced. This catches the
   slow-producer/fast-consumer starvation: if a fixture starves, some
   process's reductions stall, the assertion fails, and *that* is the M5
   trigger firing -- the oracle is also the trigger detector.
3. **No livelock (termination + bounded migrations).** The total
   migration count across the run is bounded (`<= K * M` for a small
   constant `K`): a process is migrated a bounded number of times, not
   ping-ponged forever. Asserted by a global migration counter
   (`AtomicU64` on `Environment`, incremented per handoff) checked against
   a ceiling. A livelocking steal policy blows the ceiling; the
   anti-thrash guards (M2) keep it under.

### How it stays deterministic

The oracle does not assert *wall-clock* timings (which would be flaky
across machines). It asserts *invariants over slot counts and reduction
counts*, which are deterministic given a fixed seeding and a fixed steal
policy. The schedulers run a fixed number of slots (driven explicitly,
not by a sleep); the assertions are over the resulting per-process and
per-scheduler counters. This is the "slow tests = slow code; tests as
documentation; deterministic oracles" discipline (test-discipline.md):
the fairness properties are structural, so the test is structural.

### Real `.beam` fixtures, not constructed mocks

Per ADR 0008 and the real-fixture spine, the `M` processes run a real
compiled `.beam` workload (a CPU-bound loop -- the existing `sieve` or a
purpose-built `fairness_workload.beam` compiled from `.erl` against the
`mise.toml`-pinned OTP), not a mock that asserts on a fake scheduler.
The oracle drives a real `SchedulerSet` of `N` real schedulers running
real bytecode; the migrations are real record moves over the real inbox.
A mock here would assert on the mock, not the VM (the explicit anti-
pattern). Two fixtures:

- **`fairness_balanced.beam`** -- `M` identical CPU-bound processes
  seeded all on scheduler 0. Asserts redistribution (#1) + no-starvation
  (#2). This is the steal-on-idle proof: pull-based stealing handles it,
  so it passes at M4 and gates M2.
- **`fairness_producer_consumer.beam`** -- one slow producer scheduler
  feeding a fast consumer that never idles (so never steals), with the
  producer's queue growing. This is the **M5 trigger fixture**: it
  *fails* the no-starvation assertion under steal-only (the consumer
  never steals the backlog), and that failure is the documented,
  reproducible trigger to build the periodic push-rebalance. Shipped at
  M4 marked `#[ignore]` with a backlog entry naming it the M5 gate (a
  failing test that documents the deferral, not a silent gap -- the
  scope-and-completeness discipline). When M5 lands it is un-ignored and
  must pass.

### Differential cross-check (where it applies)

Scheduling *fairness* is not byte-for-byte differential against C BEAM
(OTP's exact migration decisions are implementation-internal and not a
documented contract). So the oracle asserts *structural* fairness
properties (every scheduler used, every process progresses, bounded
migrations), not "DREAM migrates exactly when OTP does." This is the
correct read of BEAM-compat: the *observable* contract is "runnable
processes make progress and `system_info(schedulers)` is honoured," not
the internal balance arithmetic. ADR 0008's differential oracle covers
the observable surface (reductions, message order, process_info) which
migration must not perturb; the fairness oracle covers the new
structural property migration adds.

## loom DoD

The migration seams that touch the lock-free transport ship a loom
harness in their landing commit, joining the R1/R2 harnesses in
`dreamvm-resources` (the loom-buildable crate -- `dreamvm-sched` cannot
compile under `--cfg loom` due to its transitive `tokio::net` dep, the
constraint ADR 0014 already documents). The new harnesses:

1. **Migration handoff no-loss (M1).** Model `V` packing-and-sending a
   handoff while `T` drains, concurrently with a third scheduler routing
   an unrelated signal. Assert the migrated record is installed exactly
   once, never lost, never duplicated. (The records themselves are opaque
   to the loom model -- it models the `Channel` carrying an opaque
   payload, the same shape harness #1 already proves; the new assertion
   is the *request -> grant -> install* round-trip completes under every
   interleaving.)
2. **Migration FIFO flush (M1) -- harness #6 from ADR 0014.** The
   R6-deferred harness, now buildable. Model "S sends to R, S migrates
   V->T, S sends to R again" plus the third-party "Q sends to S during
   migration" race. Assert: R observes S's two sends in send order
   (the slot-boundary-pack invariant); Q's racing send reaches S at T via
   forward-on-miss, not dropped. This is the ordering proof the whole
   design hinges on.
3. **Override directory consistency (M1).** Model `V` publishing `P -> T`
   concurrently with a sibling reading `home_of(P)` to route a send.
   Assert the reader sees either the old home (and forward-on-miss
   recovers) or the new home (direct delivery) -- never a torn read that
   routes to a third scheduler. The sharded-`RwLock` (or `dashmap`)
   provides the happens-before edge; loom proves no interleaving drops or
   mis-routes.

The steal-policy harnesses (probe order, anti-thrash) are *not* loom
targets -- they are policy over the deterministic single-owner queue, not
lock-free races, and are covered by the fairness oracle (M4) with real
threads. crossbeam-deque's own loom suite covers the `Stealer`/`Worker`
internals (R3 already established this division).

## Implementation roadmap (M1-M5)

Each chunk is one cohesive commit reaching a DoD with `just gate` green;
N defaults to 1, so every chunk stays N=1 byte-identical for the real-
`.beam`-fixture suite (the migration paths are dormant until N>1 *and* an
imbalance triggers a steal). The M-series sits after R6.

### M1: the migration handoff protocol over the R2 inbox -- LANDED

The foundation: the record-move mechanism + the override directory + the
FIFO flush invariant + the forward-on-miss. No steal *trigger* yet (the
handoff is exercised by a constructed two-scheduler test that drives a
migration directly, the way R2's DoD drove cross-sched send with two
tables).

**Landed shape (as built):**

- The two variants live in `dreamvm-resources::cross_sched`:
  `CrossSchedSignal::MigrateRequest { pid, requester_home }` and
  `CrossSchedSignal::Migrate(MigratePayload)`. `MigratePayload` is a
  `Clone`/`Debug` newtype around `Box<dyn MigrationPayload + Send>` (so the
  enum's derives keep working); `MigrationPayload` is the layer-5 marker
  trait (`target_pid` + `as_any` downcast + `clone_box`). The concrete
  `MigratableProcess` (in `dreamvm-sched::migration`) owns the layer-6
  `Process` + layer-7 `Task<LatencyPolicy>` + a `runnable` flag and
  implements the trait. **Decision: `dyn` payload (one inbox/drain seam),
  not a dedicated typed channel** -- per the open-question default; the
  downcast is one `Box<dyn Any>::downcast` per rare handoff.
- `ProcessTable::pack_for_migration` (eligibility-checked remove) +
  `Pool::pack_task` (remove `Task`) on the victim; `install_migrated` on
  both for the thief. `Process::is_migratable` (system / trap / introspect
  pins) ANDed with the scheduler's `PortTable::any_owned_by` port pin.
- `MigrationOverride` on `Environment` (`Arc`-shared sharded `RwLock<HashMap>`
  keyed on `ErlPid`, `is_empty()`-guarded). **Decision: sharded `RwLock`,
  not `dashmap`** -- no new dep, per the open-question default.
  `SchedulerSet::build_with_home_of` wraps the pure resolver:
  `override.get(pid).unwrap_or_else(|| pure(pid))`. Scrubbed at exit in
  `close_owned_ports`.
- The drain arms `grant_migration` / `install_migration` +
  `route_migration_to` + the forward-on-miss guard atop
  `apply_cross_sched_signal` (now split into the guard + a local-apply).
- DoD met: `dreamvm-sched/tests/migration_handoff.rs` (constructed two-
  scheduler migrate with mailbox + link + monitor, mid-migration
  forward-on-miss, override scrub) + loom #1/#6/#override in
  `dreamvm-resources/tests/loom_migration.rs`. `just gate` green; N=1
  byte-identical (the real-`.beam`-fixture suite is unchanged).

- `CrossSchedSignal::Migrate(Box<dyn MigrationPayload + Send>)` +
  `MigrateRequest { pid, requester_home }` variants in
  `dreamvm-resources::cross_sched`; `MigratableProcess` (the concrete
  `Process` + `Task` payload) in `dreamvm-sched`/`dreamvm-process`.
- `ProcessTable::pack_for_migration(pid) -> Option<MigratableProcess>`
  (remove `Process`, eligibility-checked) and
  `Pool::pack_task(pid) -> Option<Task<P>>` (remove `Task`); paired
  `install_migrated(records)` on the thief side.
- The override directory (`Arc`-shared `Environment` field) +
  `home_of` consulting it + forward-on-miss in `drain_scheduler_inbox`.
- `apply_cross_sched_signal` arms: `MigrateRequest` (victim packs +
  replies handoff or declines), `Migrate` (thief installs + enqueues).
- DoD: a constructed two-scheduler test migrates a live process (with a
  non-empty mailbox + a link + a monitor) V->T; the process runs to
  completion on T; a message sent to it during migration arrives in
  order; loom harnesses #1(migration), #6(FIFO), #override land in
  `dreamvm-resources`. N=1 byte-identical (no override entry ever
  created, the `is_empty()` fast path).
- Commit: `feat(sched): cross-table migration handoff over the inbox (multi-sched M1)`.

### M2: the steal-on-idle trigger + anti-thrash guards -- LANDED

Wires the `None`-from-dequeue arm to probe siblings' `Stealer`s, select
candidates, and issue `MigrateRequest`s; adds the anti-thrash guards. This is
the chunk that makes the multicore runtime ACTUALLY load-balance (independent
trees across schedulers now redistribute under imbalance).

**Landed shape (as built):**

- Steal probe in `run_one`'s idle arm (before `Drained`/park):
  `Scheduler::try_steal_on_idle` (`run_loop/drain.rs`) delegates to
  `migration::StealState::probe_for_victim` -- a per-scheduler `StealState`
  (sibling stealers + notifies + home + a round-robin probe cursor seeded from
  the home index) installed by `SchedulerSet::build_with_home_of` at N>1.
  `select_candidates` prefers the victim's lower-priority lane (`normal` ->
  `high` -> `max`) and pulls a `ceil(len/2)` batch capped at `STEAL_BATCH_CAP`
  (8). The `Stealer::steal()` pop selects candidates; a declined candidate's
  stolen deque token is restored by `Pool::reenqueue_stolen` (the raw `Stealer`
  pop desyncs the `Pool.in_queue` mirror from the deque, which would otherwise
  strand the process -- the M2-specific correctness fix the redistribution test
  caught).
- `Process::is_migratable()` (trap + system-process + introspect check) ANDed
  with the scheduler's `PortTable::any_owned_by` port-pin is the victim's grant
  predicate (the M1 `grant_migration`, extended with the cooldown guard).
- The three guards: `STEAL_MIN_VICTIM_LEN` (2), `STEAL_COOLDOWN_SLOTS` (16, via a
  per-task `migrated_at_slot` stamp set from the scheduler's `slot_clock`), and a
  bounded probe budget (one `N-1` sibling sweep per idle tick). The wakeup poke
  (`StealState::notify_home`) M1 left a stub is wired: routing a `MigrateRequest`
  to a victim or a `Migrate` handoff to a thief pokes the destination's inbox
  notify.
- **Decision: the R6 transport-isolation stress test opts OUT of steal**
  (`SchedulerSet::build_with_home_of_no_steal`) because it relies on fixed
  placement; M2's redistribution is proven by its own test, not the transport
  test. `Scheduler::set_steal_enabled` pauses the probe for deterministic
  settle-to-fixpoint code.
- DoD met: `tests/steal_on_idle.rs` -- `M=24` CPU-bound busy loops seeded all on
  scheduler 0, `N=4` schedulers on 4 OS threads; asserts redistribution across
  multiple schedulers, per-process progress (no starvation), no loss/dup across
  migration, no deadlock, and a bounded migration count (`<= K * M`, the
  `Environment::migration_count` `AtomicU64`). N=1 byte-identical
  (`n1_no_steal_state_and_no_migrations` + the unchanged real-`.beam` suite). No
  new loom harness (the steal policy is over the deterministic single-owner queue;
  the M1 transport harnesses cover the inbox -- the loom-DoD division).

The M4 `fairness_balanced.beam` oracle (a real-`.beam` deterministic restatement
of this same redistribution + no-starvation gate) remains M4's chunk; M2's
real-thread `steal_on_idle.rs` is the trigger's own integration proof.

- Commit: `feat(sched): steal-on-idle trigger + anti-thrash guards (migration M2)`.

### M3: spawn-placement re-homing (the BEAM-spawn migration) -- LANDED

R6 left BEAM-initiated `spawn/1,3` placing the child on the *spawning*
scheduler (re-homing a fresh child is the same migration, deferred). With
M1's handoff in place, this is a thin policy: a freshly spawned child
whose `pid.id() % N` resolves to a sibling is migrated to its home
immediately after the spawn-intent drain (one handoff, before the child's
first slot, so no state has accumulated -- the cheapest possible
migration). This restores R6's home-by-pid-id placement *coherence* for
spawn bursts without waiting for steal-on-idle to correct the imbalance.

**Landed shape (as built):**

- `drain_spawn_intents` (`run_loop/drain.rs`) collects the child pids it
  freshly enqueues this pass and, after every child has its `Task`, calls
  `Scheduler::rehome_spawned_child` on each. The re-home resolves the
  child's home via `ProcessTable::resolve_home` (the M1 override-wrapped
  pure `pid.id() % N` -- a fresh child has no override, so this is the pure
  home); when the home is a sibling (not `cross_sched_home()`), it pushes
  the child there.
- **No override published.** The re-home reuses the M1 handoff core
  (`pack_and_route_migration`, factored out of `grant_migration`) with
  `publish_override = false`: the child moves TO its pure-resolver home, so
  the pure resolver already routes there -- writing an override would be
  redundant. The override directory stays EMPTY for spawn placement, so its
  size tracks only *genuine* (steal / M5-push) migrations and the
  `is_empty()` fast path stays hot. (M2's steal, by contrast, moves a pid
  AWAY from its pure home, so it DOES publish the override.)
- **Inert at N=1 / when paused.** `cross_sched_home()` is `None` at N=1
  (no sibling), and the re-home is gated on `steal_enabled` (so the
  deterministic settle-to-fixpoint code does not initiate fresh placement
  churn). A fresh child owns no port and carries no cooldown stamp, so it is
  always eligible when sibling-homed.
- DoD met: `dreamvm-sched/tests/spawn_placement_rehoming.rs` -- the real
  `fairness_spawn_burst.beam` fixture (one parent spawning `K=32` CPU-bound
  children) over a real `SchedulerSet` with the production `pid.id() % N`
  resolver and steal DISABLED (M3-in-isolation; M2 off so a re-homed child
  is not stolen back). Asserts every child lives on its `pid.id() % N` home
  (`home_is_local` agrees), the children spread across multiple schedulers,
  and the override directory stays EMPTY. N=1 byte-identical (the real-
  `.beam`-fixture suite is unchanged; `cross_sched_home()` is `None`).
- Commit: folded into the M3+M4 commit `feat(sched): spawn-placement
  re-homing + fairness oracle (migration M3+M4)`.

(M3 was optional-but-scoped: it is the smallest consumer of M1's handoff
and a clean exercise of the empty-state migration path, landed as the
proactive-placement complement to M2's reactive steal.)

### M4: the fairness oracle -- LANDED

The deterministic redistribution / no-starvation / bounded-migration
oracle + the two `.beam` fixtures, over a real `SchedulerSet`. M2's
real-thread `steal_on_idle.rs` is the trigger's own integration proof; M4
is the real-`.beam` restatement that makes the multicore load-balance
VERIFIABLE against committed bytecode (ADR 0008's real-fixture spine).

**Landed shape (as built):**

- `dreamvm-sched/tests/fairness_redistribution_oracle.rs` drives a real
  `SchedulerSet` of `N=4` real schedulers on 4 OS threads. Both fixtures
  are genuine compiled `.beam` (`spin/1` countdown stays runnable across
  slots so its `reductions` advance every slot it runs).
- **`fairness_balanced.beam`** (`balanced_workload_redistributes`, GREEN):
  `M=24` identical `spin` processes seeded all on scheduler 0, the other
  `N-1` idle. Asserts (1) redistribution -- the seeded work spreads across
  more than one scheduler + no loss / no dup; (2) no starvation -- every
  seeded process's reductions advanced; (3) bounded migrations -- the
  `Environment::migration_count` (`AtomicU64`) stays under a `K * M`
  ceiling (`K = 8`). All assertions are over slot / reduction COUNTS, never
  wall-clock; the threads drive to a quiescence barrier + a bounded settle
  and the counters are read post-join, so the conclusions are
  deterministic. This is the M2 redistribution + no-starvation gate.
- **`fairness_producer_consumer.beam`**
  (`producer_consumer_starves_under_steal_only`, shipped `#[ignore]`): the
  topology pull cannot balance -- every sibling `1..N` runs an always-busy
  consumer (a co-located producer feeds it so its mailbox never drains ->
  it never blocks -> its scheduler never idles -> never steals), while
  scheduler 0 holds a CPU-bound backlog. The redistribution assertion FAILS
  under steal-only (verified: `0` backlog processes move off scheduler 0
  because no sibling idles to steal them). This is the named, reproducible
  M5 trigger; when M5 (periodic push-rebalance) lands, un-ignore it -- the
  push drains the over-full scheduler and it must pass.
- Commit: `feat(sched): spawn-placement re-homing + fairness oracle (migration M3+M4)`.

### M5: periodic push-rebalance -- LANDED

The OTP `check_balance` push half, built once the producer/consumer fixture
demonstrated steal-only starvation. Reuses M1's handoff (PUSH direction): on the
balance cadence, an over-full scheduler pushes its lower-priority tail toward its
shortest sibling. This closes the migration series -- the runtime now balances
via BOTH pull (M2 steal-on-idle) and push (M5 periodic rebalance).

**Landed shape (as built):**

- The trigger fires from `run_one`'s pre-dispatch region (after
  `drain_scheduler_inbox`, before `pool.dequeue`), gated on the balance cadence
  `slot_clock % REBALANCE_INTERVAL_SLOTS == 0`. Running it there -- not in the
  idle arm -- is the whole point: a never-idle scheduler still reaches it once
  per cadence on every active slot, so a backlog its siblings cannot steal still
  drains. `Scheduler::try_push_rebalance` delegates to
  `migration::StealState::probe_for_push_target`, which compares THIS scheduler's
  run-queue depth (`stealers[home]`) against its shortest sibling's and, when the
  gap exceeds `PUSH_IMBALANCE_WATERMARK`, sheds a `PUSH_BATCH_CAP`-capped batch
  from its own lower-priority lane (`normal` -> `high` -> `max`, the same tail
  preference as the steal selector).
- **Push reuses the M1 handoff, one fewer hop than pull.** The over-full
  scheduler is BOTH selector and packer (it owns the records), so -- unlike
  steal, which needs a `MigrateRequest` round-trip to ask the victim to pack --
  it packs DIRECTLY under its own `&mut` and routes one `Migrate` handoff per
  candidate via `pack_and_route_migration(pid, target_home, publish_override =
  true)` (the SAME core M2's `grant_migration` calls, with the override published
  because the pushed pid moves AWAY from its pure-resolver home). The target
  sibling installs the records at its next slot's drain, exactly as on the pull
  path. The wakeup poke (`notify_home`) nudges a parked target.
- **Three anti-thrash guards.** (1) `REBALANCE_INTERVAL_SLOTS` (512) -- the
  cadence, DREAM's slot-count analogue of OTP's `2000 * CONTEXT_REDS`
  reduction cadence (`erl_process.c:63`); a push fires only for a PERSISTENT
  imbalance no pull corrected between passes. (2) `PUSH_IMBALANCE_WATERMARK` (4,
  above `STEAL_MIN_VICTIM_LEN` so push and pull do not fight a shallow queue) --
  only push when the gap to the shortest sibling is unambiguously corrective.
  (3) The shared `STEAL_COOLDOWN_SLOTS` recency pin -- `try_push_rebalance`
  checks each candidate's `migrated_at_slot` and re-enqueues (not pushes) a
  just-arrived one, so the push cannot ping-pong a process straight back out --
  plus `PUSH_BATCH_CAP` and the `migration_count` ceiling the oracle asserts.
- DoD met: `fairness_producer_consumer.beam`
  (`producer_consumer_redistributes_under_push_rebalance`) un-ignored and GREEN
  -- the over-full scheduler 0's backlog redistributes off it even though every
  sibling runs an always-busy consumer that never idles to steal. The balanced
  fixture (`balanced_workload_redistributes`) and the M2/M3 regressions stay
  green; the M1 loom harnesses (`loom_migration.rs` #1/#6/#override) still pass
  (the push adds no new lock-free primitive -- it reuses the M1 `Channel`
  transport + the override, both already loom-modelled, so no new harness per the
  loom-DoD division). N=1 byte-identical: `self.steal` is `None`, so the trigger
  is a no-op and the real-`.beam`-fixture suite is unchanged.
- Commit: `feat(sched): periodic push-rebalance (migration M5 -- the migration series closer)`.

## Correctness / BEAM-compat invariants (the acceptance bar)

Migration must hold every R1-R6 invariant *plus* its own. The real-
`.beam`-fixture suite + the fairness oracle are the gate:

1. **A process lives in exactly one scheduler's tables at a time** --
   migration moves it atomically *at a slot boundary*: removed from `V`'s
   `Pool` + `ProcessTable` and absent from both before installed on `T`,
   with no window where it runs on either. The override + forward-on-miss
   ensure no signal is lost during the transit window. (ADR 0014
   invariant #3, extended to "moves coherently.")
2. **Per-sender FIFO message order across migration** -- the slot-
   boundary-pack invariant (a process is packed only between slots) +
   the single-receiver-inbox FIFO + forward-on-miss. Loom-proven (#6).
   (ADR 0014 invariant #2, now discharged.)
3. **Trap futures never cross schedulers** -- a `TrapWaiting` process is
   never in a run queue, so never a steal candidate, so never migrated.
   Enforced by construction. (ADR 0014 invariant #5, unchanged.)
4. **Pinned processes never migrate** -- a port-owning process is
   `!is_migratable()`, the direct analogue of OTP's
   `ERTS_RUNQ_BOUND_FLAG`. (ADR 0014's port-pin consequence, made the
   migration eligibility test.)
5. **No starvation, no livelock** -- the fairness oracle's bounded-slot
   progress + bounded-migration assertions. The anti-thrash guards keep
   migration count bounded; the (deferred) push-rebalance covers the
   topology steal-on-idle cannot.
6. **N=1 byte-identical** -- no override entry is ever created, the
   steal probe has no sibling, the handoff variant is never enqueued. The
   deterministic suite is unchanged through the whole M-series.

## Open questions (decide with data at M2/M4)

1. **Batch steal size cap.** OTP caps at 100; DREAM's handoff is a record
   *move*, not a pointer swap, so a large batch is a large inbox payload.
   Start at half-the-lane capped to a small `STEAL_BATCH_CAP` (e.g. 8-16)
   and tune against the ring / spawn workloads at M2.
2. **`dyn MigrationPayload` vs a dedicated typed migration channel.** The
   `Box<dyn>` route reuses the one inbox notify/drain; a separate
   concretely-typed channel avoids the downcast but doubles the
   slot-boundary drain seams. Measure the downcast cost at M1; default to
   `dyn` (one seam) unless it shows on a migration-heavy profile.
3. **Override map structure.** Sharded `RwLock<HashMap>` (no new dep) vs
   `dashmap` (already pulled? check the lockfile). Default to sharded-
   `RwLock` mirroring the `Channel`'s hand-rolled choice; switch to
   `dashmap` only if contention shows (it will not at v0.6 migration
   frequency).
4. **Steal latency vs eager run.** The two-slot acquire latency (request,
   grant, install) is negligible for an idle scheduler. If a benchmark
   shows idle-acquire latency mattering, a fast-path where the thief runs
   the stolen process *in the install slot* (rather than the slot after)
   is a bounded optimisation -- but it complicates the slot state
   machine, so defer unless measured.

## Acceptance

Five chunks (M1-M5) -- **the migration series is COMPLETE.** `just gate` green
per chunk, the real-`.beam`-fixture suite N=1 byte-identical throughout. M1
landed the handoff (constructed-two-scheduler DoD + loom #1/#6/#override). M2
landed steal-on-idle. M3 (optional-scoped) + M4 landed together (one commit):
M3 re-homes BEAM spawns to their pid-id home over the M1 handoff (no
override, since the destination is the pure home); M4 landed the
deterministic fairness oracle over a real `SchedulerSet`
(`fairness_balanced.beam` GREEN gates redistribution + no-starvation +
bounded migrations; `fairness_producer_consumer.beam` shipped `#[ignore]`d as the
M5 trigger). M5 landed the periodic push-rebalance: on the balance cadence an
over-full scheduler pushes its tail toward its shortest sibling over the M1
handoff (push direction), un-ignoring `fairness_producer_consumer.beam`
(`producer_consumer_redistributes_under_push_rebalance`) GREEN -- the runtime now
balances via both pull AND push. The scope doc
(`docs/crates/dreamvm-sched.md`) "Multiple schedulers and migration" entry + the
multi-scheduler deferral note update as each chunk lands.

## References

- `docs/decisions/0014-multi-scheduler-runtime.md` -- the runtime ADR;
  amended with the move-via-inbox ownership decision + the override
  directory (the discharge of the "After R6" migration deferral).
- `docs/design/multi-scheduler-runtime.md` -- the R1-R6 architecture;
  "After R6" scoped this follow-on, "FIFO ordering invariant" named the
  flush, loom harness #6 was deferred here.
- `docs/design/scheduler-environment-decomposition.md` -- invariant #4
  (per-sender FIFO as the H4 acceptance bar).
- OTP source: `~/github/erlang/otp/erts/emulator/beam/erl_process.{c,h}`
  -- `erts_try_change_runq_proc` (`erl_process.h:2702`, the atomic re-home
  + `ERTS_RUNQ_BOUND_FLAG` pin); `try_steal_task_from_victim`
  (`erl_process.c:4468`, steal-half-capped-at-100);
  `try_steal_task` (`erl_process.c:4640`, the idle-steal entry);
  `check_balance` (`erl_process.c:4894`) + `ERTS_RUNQ_CHECK_BALANCE_REDS_PER_SCHED`
  (`erl_process.c:63`, the push-rebalance cadence); the proxy-process
  forward (`erl_process.c:6460`).
- DREAM source: `crates/dreamvm-sched/src/scheduler_set.rs` (the R6
  `SchedulerSet`, `home_index`, `sibling_stealers`, `build_with_home_of`);
  `crates/dreamvm-sched/src/pool.rs` + `task.rs` (the by-value `Pool.tasks`
  / `Task<P>` the handoff moves); `crates/dreamvm-sched/src/queue.rs`
  (`StealHandles`, the per-lane `Stealer` seam, lower-priority-first
  policy note); `crates/dreamvm-sched/src/run_loop/mod.rs:291` (the
  idle-arm steal trigger site, the slot prologue drain order);
  `crates/dreamvm-process/src/table.rs` (`home_is_local`,
  `try_route_cross_sched`, `install_cross_sched_outbox`, the by-value
  `processes` map); `crates/dreamvm-resources/src/cross_sched.rs`
  (`CrossSchedSignal`, `Channel`, the inbox transport the handoff extends).
- ADR 0008 (differential testing -- the fairness oracle asserts
  structural fairness, not OTP-exact balance arithmetic), ADR 0009
  (feature-gated `unsafe` -- the override map + handoff add none; the
  `Stealer` `unsafe` lives in the audited crossbeam-deque).
