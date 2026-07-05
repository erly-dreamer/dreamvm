# Multi-scheduler runtime: the N-thread BEAM scheduler

**Status: COMPLETE (R1-R6 landed).** This is the architecture decision
for DREAM's multi-scheduler runtime -- the headline v0.6 substrate item
and the lever for the measured ring-throughput (~98x) and spawn-cost
gaps. A single scheduler loses any multi-core comparison against C BEAM;
this doc decides how DREAM runs N BEAM-scheduler threads over the shared
`Arc<Environment>` that `scheduler-environment-decomposition.md` (chunks
1-8) makes possible. **All six runtime chunks (R1-R6) have landed:** the
runtime spawns N real OS scheduler threads over one `Arc<Environment>`,
cross-thread send/signal/link/monitor/exit delivery is proven (real-thread
stress test + loom), and the runtime facts (`schedulers`, `smp_support`,
`multi_scheduling`) report OTP-truth. Two scoped follow-ons remain (with
triggers, not silent defers): cross-table process migration / steal-on-idle
work-pulling, and the `DistInboxRouter` N-shard cross-node fan-out -- see
"After R6" below.

The companion ADR is `docs/decisions/0014-multi-scheduler-runtime.md`
(the core commitment); this doc is the full architecture + roadmap.

## The decision in one paragraph

**N dedicated OS threads (`std::thread`), one BEAM scheduler per thread,
each owning its own run queue + `ProcessTable` and sharing one
`Arc<Environment>`. Tokio stays a separate multi-thread async runtime
that every scheduler thread `Handle::enter()`s but never runs a
scheduler loop on.** Async-BIF trap futures are `handle.spawn`ed onto
tokio's worker pool (off the scheduler threads entirely) and the owning
scheduler polls the resulting `JoinHandle` at slot boundaries.
Work-stealing across the N run queues uses a Chase-Lev deque
(`crossbeam-deque`) with an OTP-faithful balance-check cadence.
Cross-scheduler message/signal delivery goes through a per-scheduler
MPSC inbox (the same slot-boundary-drain pattern the dist inbox already
uses). This is option (a) from the mandate. It is also **what DREAM
already does for N=1**: the daemon drives `scheduler.run_one()` on a
dedicated `std::thread::spawn` thread named `dreamvm-scheduler`, entered
into the tokio runtime, while tokio's workers handle the I/O driver and
the spawned trap tasks (`daemon_cmd.rs::drive_scheduler_until_signal`,
the "Why the std::thread split" comment block). Multi-scheduler is N of
those threads. We are generalising a proven topology, not inventing one.

## Why option (a), not (b) or (c)

### (b) "tokio workers double as schedulers" -- rejected

The tempting shape is: each BEAM process is a tokio task, the scheduler
loop *is* a tokio task, and tokio's work-stealing runtime gives us
multi-core for free. It is the wrong fit, on four independent grounds,
each load-bearing:

1. **The interpreter dispatch loop is synchronous and long-running.**
   `Dispatcher::run()` (`dreamvm-interp`) executes up to
   `LatencyPolicy::SLOT_BUDGET = 4000` reductions
   (`crates/dreamvm-interp/src/lib.rs:587`; matches C BEAM's
   `CONTEXT_REDS 4000`, `~/github/erlang/otp/erts/emulator/beam/erl_vm.h:53`)
   in one synchronous call with no `.await` points inside. Running that
   as a tokio task means a CPU-bound BEAM process holds a tokio worker
   for the entire slot with no yield-to-runtime. tokio's cooperative
   scheduler assumes tasks `.await` frequently; a 4000-reduction
   synchronous burst is exactly the "blocking the executor" anti-pattern
   tokio documents against. We would need `block_in_place` or
   `spawn_blocking` per slot, which defeats the point (those move work
   to a blocking pool that is itself just OS threads -- i.e. option (a)
   with extra indirection and tokio's task overhead on the hot path).

2. **BEAM's preemption is reduction-counted, not await-driven.**
   Fairness in BEAM is "yield after N reductions at a function
   boundary" (`fcalls` accounting, `erl_process.c`'s context-switch on
   `fcalls <= 0`). DREAM already implements this:
   `LatencyPolicy::should_yield(fcalls) = fcalls <= 0`
   (`crates/dreamvm-interp/src/lib.rs:716`), and the interpreter returns
   `InterpError::Yielded { resume_ip }` which the run loop re-enqueues
   (`run_loop/mod.rs:1091`). This is a *cooperative scheduler we
   already own and control*. Mapping it onto tokio's task budget
   (`tokio::task::coop`) would mean reconciling two independent
   preemption accountants -- BEAM reductions and tokio's coop budget --
   that count different things. The reduction counter must stay the sole
   fairness authority for BEAM-compat (`process_info(Pid, reductions)`,
   `+S` scheduling fidelity); tokio's budget is invisible to it.

3. **The slot-boundary state machine wants exclusive `&mut` access to
   per-scheduler state.** `run_one` (`run_loop/mod.rs:159`) does a large
   synchronous sequence per slot: drain timers, drain signal wakeups,
   deliver async-IO, resume traps, drain dist inbox, dequeue, dispatch,
   accumulate reductions, GC at the boundary, drain spawn intents,
   handle the exit/yield/wait/trap result. All of it touches `&mut
   self.pool` and `&mut self.table`. This is a textbook single-owner
   event loop. Sharing it across tokio tasks would force `Arc<Mutex<>>`
   around the run queue and process table -- the per-scheduler state
   that OTP keeps *lock-free and thread-local* in `ErtsSchedulerData`
   (`erl_process.h:687`; `current_process`, `run_queue`, `reductions`,
   `virtual_reds` are all per-scheduler, never shared). A
   thread-per-scheduler keeps that state as plain owned fields with
   zero synchronisation, exactly mirroring OTP.

4. **Thread-locals would have to die.** The slot-scoped per-VM thread-
   locals (`async_bif::CURRENT_VM_STATE`, `vm_registries`,
   `socket_delivery`) are installed at slot entry and cleared at slot
   exit on a *stable thread per scheduler*. Under tokio-task scheduling
   a task can migrate between workers across `.await` points; a thread-
   local set before an await is not guaranteed to be visible after. The
   whole per-VM-isolation arc (Phases 1/1.5/2) is built on "the
   scheduler owns a stable OS thread for the duration of a slot." Option
   (a) preserves that invariant for free.

### (c) hybrid -- rejected as premature

A hybrid (e.g. latency pool on dedicated threads, a "dirty" pool on
tokio tasks) has a real future home: **dirty schedulers**. OTP's dirty
CPU/IO schedulers (`+SDcpu`/`+SDio`) run blocking NIFs off the normal
schedulers. When DREAM grows a NIF ABI, dirty-scheduler work is a
natural fit for tokio's `spawn_blocking` pool. But that is a *separate,
later* axis (scope doc `dreamvm-sched.md` "Dirty schedulers" deferral),
and folding it into the core multi-scheduler decision now would be
exactly the "we might need this someday" abstraction the simplicity
stewardship doc warns against. The core BEAM schedulers are dedicated
threads; dirty work, if and when it lands, layers on top via the
already-present tokio runtime. No hybrid in the core design.

### Why option (a) is also the lowest-risk landing

The N=1 case is already option (a) in production. The decomposition
chunks 1-8 make `Environment` shareable without changing cardinality.
The multi-scheduler flip is then "construct N schedulers instead of 1,
spawn N threads instead of 1, add cross-scheduler send + work-stealing."
Every prior chunk stays single-scheduler-green. The risk is concentrated
in the cross-scheduler seam (send/signal + stealing), which is testable
in isolation with loom before the N>1 flip.

## The N-thread topology

```
                      Arc<Environment>  (atoms, code, ETS, BIF tables, persistent_term)
                              |  shared, internally synchronised (decomposition H1-H3)
        +---------------------+---------------------+----------- ... ---+
        |                     |                     |                   |
   Scheduler 1           Scheduler 2           Scheduler 3   ...   Scheduler N
   (OS thread)           (OS thread)           (OS thread)         (OS thread)
   - run queue (deque)   - run queue (deque)   - run queue         - run queue
   - ProcessTable        - ProcessTable        - ProcessTable      - ProcessTable
   - SchedulerIo         - SchedulerIo         - SchedulerIo       - SchedulerIo
   - inbox (MPSC rx)     - inbox (MPSC rx)     - inbox             - inbox
   - SchedulerId(1)      - SchedulerId(2)      - SchedulerId(3)    - SchedulerId(N)
        |                     |                     |                   |
        +------ work-steal (crossbeam-deque Stealer handles) ----------+
        |                     |                     |                   |
        +---- Handle::enter() ----------------------+------- ... -------+
                              |
                  tokio multi-thread runtime  (separate worker pool)
                  - mio I/O driver (sockets, dist accept, ports)
                  - spawned trap futures (gen_tcp/ssl/pg/file/io async work)
```

The scheduler threads run BEAM. The tokio workers run async I/O. They
meet at exactly two seams: (1) a scheduler `handle.spawn`s a trap future
onto tokio and later polls its `JoinHandle`; (2) tokio I/O tasks push
events onto a scheduler's MPSC inbox and `notify` it. Both seams already
exist for N=1.

### Number of schedulers

`N = +S` flag, defaulting to the online CPU count
(`std::thread::available_parallelism()`), exactly as OTP defaults
`+S` to the detected logical-CPU count. The daemon already maps a
CPU-count value onto tokio's `worker_threads`
(`daemon_cmd.rs:685-715`); the BEAM-scheduler count is a *separate*
number (it sizes the scheduler-thread pool, not tokio's workers). The
tokio pool can be smaller -- its job is I/O multiplexing, not BEAM
execution, so it does not need to scale 1:1 with scheduler threads.
`erlang:system_info(schedulers)` / `schedulers_online` /
`logical_processors` report `N` (fixing the `multi_scheduling ->
disabled` parity bug, `coverage-status.md`, also called
out in the decomposition's Chunk 8).

## Run queues and work-stealing

### Per-scheduler run queue

Each scheduler keeps its `Pool<LatencyPolicy>` run queue as today, but
the deque becomes a **Chase-Lev work-stealing deque** (`crossbeam-deque`
`Worker`/`Stealer`). The owning scheduler pushes/pops its own end
(LIFO-friendly for cache locality, like crossbeam's `Worker::push` /
`pop`); sibling schedulers steal from the other end via cloned
`Stealer` handles. This is the standard Chase-Lev design (the same
algorithm Rust's own runtime ecosystem -- tokio, rayon, crossbeam --
use for their work-stealing pools).

Rationale for crossbeam-deque over a hand-rolled deque: work-stealing
deques are notoriously easy to get subtly wrong (the ABA / overflow /
steal-vs-pop races). `crossbeam-deque` is the audited, loom-tested,
widely-deployed implementation. ADR 0009 (`unsafe` discipline) is
satisfied: the `unsafe` lives in the dependency, not in DREAM, and the
dependency carries its own concurrency-test evidence. Adding the dep is
the right call vs forking a Chase-Lev into `dreamvm-sched`; per the
identity-types-live-once spirit, we do not re-implement a solved
concurrency primitive.

**Priority interaction.** DREAM's run queue is priority-ordered
(`PriorityQueue`, four levels: Max/High/Normal/Low). A single Chase-Lev
deque is not priority-aware. The faithful structure is **one Chase-Lev
deque per priority level per scheduler** (4 deques), with the owner
draining highest-priority-non-empty first -- mirroring OTP, where each
`ErtsRunQueue` holds separate `ErtsRunPrioQueue` structures per priority
band (`erl_process.h`, `ErtsRunQueue.procs.prio[]`). Stealing prefers
the victim's lower-priority work first (you steal Normal/Low before you
steal a victim's High, so the victim keeps its urgent work) -- a
deliberate, documented policy, not an accident of the data structure.
The existing `PriorityQueue` wrapper (`queue.rs`) keeps its public API;
its backing store swaps from `VecDeque`-per-level to
`crossbeam_deque::Worker`-per-level. The `in_queue` membership
`HashSet` stays per-scheduler (it guards against double-enqueue within
one scheduler; cross-scheduler stealing removes from the source deque
atomically so a stolen pid cannot be in two queues at once).

### Balance / migration cadence

OTP runs `check_balance` every `ERTS_RUNQ_CHECK_BALANCE_REDS_PER_SCHED
= 2000 * CONTEXT_REDS` reductions (`erl_process.c:63`), computing
migration paths (`erts_migration_paths`, `erl_process.c:4785`) that
push/pull processes between run queues toward balance, plus on-demand
`try_steal_task` (`erl_process.c:4640`) when a scheduler goes idle.
DREAM adopts the **steal-on-idle half** faithfully and the **periodic
rebalance half** in a simplified form:

- **Steal-on-idle (primary).** When a scheduler's own run queue is
  empty, before parking it attempts to steal a batch from the busiest
  sibling (probe siblings round-robin starting from a randomised offset,
  steal from the first with stealable work). This is `try_steal_task`'s
  role and is what actually moves the ring/spawn workloads onto idle
  cores. It is the high-value, low-complexity piece.
- **Periodic rebalance (secondary, deferred-but-scoped).** OTP's full
  `check_balance` migration-path computation (fullsched detection,
  emigrate/immigrate masks, `ERTS_RUNQ_FLG_*`) is a large, subtle
  subsystem. DREAM does **not** copy it wholesale at first. Steal-on-
  idle alone gives near-OTP throughput on the named workloads (ring,
  spawn, list-compute) because those generate burst imbalance that
  idle-stealing corrects immediately. A periodic light rebalance (every
  ~`2000 * SLOT_BUDGET` reductions a scheduler with a long queue pushes
  its tail toward a shorter sibling) lands as a *later* chunk if a
  fairness oracle shows steal-on-idle starves a slow-producer/fast-
  consumer topology. Documented as scoped follow-on, not silently
  dropped (per scope-and-completeness.md: a deferral with a real
  engineering reason and a trigger, not "we'll get to it").

**Spawn placement.** A newly spawned process is placed on the spawning
scheduler's run queue by default (cache-warm: parent and child share
heap-adjacent data, and the child often receives the parent's first
message). OTP does the same -- a spawned process inherits the parent's
run queue unless balance migrates it (`erl_process.c`'s
`erts_get_runq_proc` + bound-queue logic, `erl_process.c:6442`).
Imbalance from spawn bursts is corrected by steal-on-idle, which is
precisely the spawn-cost workload's need.

## Cross-scheduler send and signal delivery (the H4 keystone)

This is the genuinely new problem the decomposition explicitly deferred
(its H4). `ProcessTable` is per-scheduler: scheduler A owns the
`HashMap<ErlPid, Process>` for the processes *it* runs. `bif_send` to a
pid owned by scheduler B cannot reach B's table directly (`&mut self`
single-owner). The same is true for every signal: link/unlink, monitor
DOWN, exit, group-leader, port-data, timer fire targeting a remote-
scheduler pid.

### The mechanism: per-scheduler MPSC inbox, slot-boundary drain

Each scheduler owns an **MPSC receiver** for cross-scheduler traffic;
every other scheduler (and tokio I/O tasks, and dist) holds a cloned
**MPSC sender** to it. This is *exactly the pattern the dist inbox
already uses* (`SchedulerIo::dist_inbox_tx/rx`, drained at slot entry by
`drain_dist_inbox`, `run_loop/mod.rs:207`). We generalise it:

- A send/signal whose target pid is owned by *this* scheduler stays on
  the fast path: direct `self.table.send(...)` exactly as today. The
  common case -- a process messaging another process the same scheduler
  runs -- pays zero cross-thread cost.
- A send/signal whose target is owned by *another* scheduler is enqueued
  onto that scheduler's MPSC inbox as a `CrossSchedSignal { target,
  payload }`, and the target scheduler is `notify`d (the same
  `tokio::sync::Notify` idle-wake the dist inbox uses,
  `io.rs:dist_inbox_notify`). The target drains its inbox at slot entry
  (a new drain in the `run_one` prologue, ordered alongside
  `drain_dist_inbox`), delivering each into the local mailbox/signal
  queue and waking the parked target.

### Routing: which scheduler owns a pid?

A pid must resolve to its owning scheduler in O(1) without a global
lock. Two faithful options, decided in favour of the first:

1. **Encode the scheduler id in the pid's serial/creation bits at spawn,
   backed by a lock-free global "pid -> scheduler" directory only for
   migration.** A pid spawned on scheduler `k` records `k` as its home;
   the sender computes the home from the pid. On migration (work-steal),
   the stealing scheduler updates a shared `dashmap`/sharded-`RwLock`
   `pid -> current_scheduler` override. The fast path reads the
   home-from-pid; the slow path (after a migration) consults the
   override. This mirrors OTP's proxy-process mechanism for a process
   that has migrated run queues (`erl_process.c:6460`,
   `erts_set_runq_proc` + proxy).

2. ~~A single global `Arc<DashMap<ErlPid, SchedulerId>>` consulted on
   every send.~~ Rejected: every cross-scheduler send hits the shared
   map even in the no-migration common case, and intra-scheduler sends
   would still pay a lookup to discover they are local. The home-in-pid
   scheme keeps the local-send fast path lock-free.

The **`DistInboxRouter` sharding already anticipates this**: its
`shards: Vec<DistInboxSender>` and the documented `target_shard` swap
point (`dist_inbox.rs:548`, "route by target pid e.g. `pid.id() %
shards.len()`") become the *same* mechanism -- the router fans an
incoming dist event to the shard (= scheduler inbox) that owns the
target pid. `NodeDown` fans out to all shards (every scheduler must
process nodedown). So the dist-inbox sharding backlog item and the
cross-scheduler-send item are **one mechanism**, not two.

### FIFO ordering invariant (BEAM-compat, non-negotiable)

BEAM guarantees per-sender-to-receiver message-order preservation. With
cross-scheduler delivery this means: messages from a single sender S to
a single receiver R must arrive at R's mailbox in send order. An MPSC
channel from S's scheduler to R's scheduler preserves order *for that
sender pair* because S runs on one scheduler at a time and pushes in
program order, and the channel is FIFO. The subtle case: S sends to R,
then S migrates to a different scheduler and sends to R again -- the two
messages travel different inbox channels and could reorder. **Resolution:
flush S's pending cross-scheduler sends to each distinct target before S
migrates** (migration is a slot-boundary event; the outbound queue is
drained at slot boundaries anyway). A migrating process carries no
un-flushed cross-scheduler sends. This is the acceptance bar the
decomposition's invariant #4 records, made concrete. Loom tests this
directly (below).

## Async-BIF trap/resume integration (already multi-scheduler-shaped)

The trap/resume model needs **zero structural change** for multi-
scheduler; it was built decoupled. Walk the path:

1. A process on scheduler `k` calls a blocking I/O BIF (`gen_tcp:recv`,
   `ssl:*`, `pg:*`, `io:format` to a live GL, `file:*` async). The BIF
   calls `trap_io(fut)` (`dreamvm-bif-inet/src/trap.rs:62`), which does
   `handle.spawn(fut)` onto the **tokio runtime** -- not the scheduler
   thread -- and wraps the `JoinHandle` as the trap future
   (`trap.rs:80`). The actual I/O runs on a tokio worker, fully off
   scheduler `k`.
2. The BIF returns `BifReturn::Trap(future)`; the interpreter installs
   it on `Process.pending_trap` and the run loop parks the process in
   the distinct `TrapWaiting` status (`run_loop/mod.rs:1116`). Scheduler
   `k` moves on to its other runnable processes -- the trap does **not**
   block the scheduler thread (this is the whole point of the
   `Handle::block_on` ban in stewardship/resilience.md).
3. Scheduler `k` polls `pending_trap` with a **noop waker** once per slot
   in `resume_completed_traps` (`run_loop/drain.rs:966`). When the
   `JoinHandle` is ready, `k` writes the result into `X[0]` (or the
   exception slot) and wakes the process Runnable.

Why this is already correct under N schedulers:

- **The trap future is `Send + 'static`** (`trap_io`'s bound,
  `trap.rs:64`). The process and its `pending_trap` live in scheduler
  `k`'s `ProcessTable`; only `k` ever polls it. No other scheduler
  touches that future. There is no shared-future contention.
- **`async_bif::owning_pid_attribution()` is already per-VM, per-slot,
  per-thread-correct.** The `CURRENT_PID` thread-local was replaced by a
  per-VM `Arc<AsyncBifVmState>` installed into a slot-scoped thread-local
  at slot entry (`async_bif.rs:116`, `set_current_vm_state`). Each
  scheduler thread installs *its own slot's* state; a BIF on scheduler
  `k` reads exactly the pid `k` stamped. The module's own doc already
  states the multi-scheduler contract (`async_bif.rs:13-23`): "two
  Schedulers in the same process each carry their own
  `Arc<AsyncBifVmState>` and install distinct arcs per slot." **This is
  the resolution of the `CURRENT_PID` multi-scheduler-safety backlog
  item: it is already done; the multi-scheduler chunk only adds a loom
  test that two scheduler threads stamping concurrently never cross-
  contaminate.** No code change, a verification.
- **One subtlety: trap completion may need cross-scheduler wake if the
  process migrated mid-trap.** A `TrapWaiting` process does **not**
  migrate (it is not in any run queue -- it is parked, not runnable;
  `pool.park`). So the scheduler that armed the trap is the scheduler
  that resumes it. The trap future never crosses schedulers. Clean.

The only multi-scheduler change in the trap area is **per-scheduler
trap polling**: today `resume_completed_traps` iterates *the* table;
under N schedulers each scheduler iterates *its own* table's
`TrapWaiting` processes. That is automatic once `ProcessTable` is
per-scheduler -- no new code, the existing loop already operates on
`self.table`.

## The Send + Sync plan, per shared structure

The decomposition (chunks 1-8) makes `Environment` `Sync`. The multi-
scheduler runtime adds the cross-scheduler seam. Here is every structure
that must be `Send`/`Sync` and how.

| Structure | Today | Multi-scheduler requirement | Plan |
|---|---|---|---|
| `Environment` | owned by `Scheduler` | `Sync` (shared `Arc`) | **Decomposition chunks 1-8.** Frozen BIF tables `Arc<BifDispatch>` (no lock); ETS/code/modules/path interior-locked; scalars atomic; atoms/persistent-term/vm-registries/socket/async-bif already `Arc + Sync`. This doc depends on it, does not re-do it. |
| `Scheduler` | moved into `std::thread::spawn` (N=1 daemon) | `Send` | **Already `Send`** -- it crosses the thread boundary today (`daemon_cmd.rs::drive_scheduler_until_signal` takes it by value into `thread::spawn`). N>1 spawns N of them. The `Arc<Environment>` clone is the only shared field; the rest (pool, table, io, id) are owned per thread. |
| Run queue (`Pool` deque) | `VecDeque`-per-priority, per-scheduler | per-scheduler `Worker`, siblings hold `Stealer` (both `Send`) | Swap backing to `crossbeam_deque::{Worker, Stealer}`. `Stealer` is `Send + Sync + Clone`; each scheduler holds the other N-1 schedulers' `Stealer`s for steal-on-idle. |
| `ProcessTable` | per-scheduler `HashMap`, `&mut self` | stays per-scheduler (not shared); needs an MPSC **inbox** for cross-sched signals | No lock on the table. Add `SchedulerInbox { rx: Receiver<CrossSchedSignal> }` to `SchedulerIo`; senders are `Sender<CrossSchedSignal>` (`Send + Clone`). The table itself never crosses threads; only `CrossSchedSignal` values do, so the *signal payload* (Term, ref, reason) must be `Send` -- which `Term` already is (it is moved across the dist inbox today). |
| Signal queue | per-process `VecDeque<Signal>` inside `Process` | per-process, never shared across threads | **No change to the per-process queue.** The MPSC inbox is the *transport*; the destination scheduler drains the inbox and pushes into the local `Process.signal_queue` under its own `&mut`. The "signal queue MPSC" backlog item is satisfied by the *inbox* MPSC, not by making `SignalQueue` itself concurrent. This is the correct read of OTP: per-process signal queues are single-consumer (the running scheduler); cross-scheduler delivery is an enqueue onto the *scheduler's* in-queue, not a concurrent push into the process. (OTP: `erts_proc_sig_send_*` enqueues into the receiver's *outer* signal queue under the receiver's main lock / the sig-queue lock; the running scheduler is the sole consumer.) |
| `PortTable` | per-scheduler in `SchedulerIo` | per-scheduler; ports pinned to owner's scheduler | **`PortTable` Send is needed because `SchedulerIo` moves with the `Scheduler` into its thread.** Ports do not migrate at v0.6 (decomposition H6): a process owning ports is pinned to its scheduler (not stolen) until port-migration lands. Make `PortTable: Send` (its tokio handles and channel ends are already `Send`); the `data_notify` `Arc<Notify>` is `Send + Sync`. The "PortTable Send+Sync" backlog item: `Send` is required now; `Sync` is **not** -- no two schedulers share one `PortTable` (each owns its own). Mark the item resolved-as-`Send`-only with this reasoning. |
| `DistInboxRouter` | `shards: Vec<Sender>`, `shards[0]` only | shard-per-scheduler, route by target pid | Already designed for it (`dist_inbox.rs:550`). The router lives in the dist/node layer, holds one inbox sender per scheduler, routes by the pid's home scheduler (same routing function as cross-scheduler send), fans `NodeDown` to all. |
| `async_bif::CURRENT_PID` | per-VM `Arc<AsyncBifVmState>`, slot-scoped TL | per-thread stable for the slot | **Already correct** (above). Add a loom test; no code change. |

The throughline matches OTP exactly: **per-scheduler execution state is
owned and lock-free; shared identity/content tables (atoms, code, ETS)
carry their own internal locking; cross-scheduler communication is an
enqueue onto the destination scheduler's in-queue, not a shared mutable
structure.** DREAM adds no lock OTP does not have, and shares no mutable
state OTP keeps thread-local.

### Process placement and the `&mut self.table` boundary

A consequence worth stating plainly: a `Process` lives in exactly one
scheduler's `ProcessTable` at a time. Any operation that needs `&mut
Process` runs *on that process's owning scheduler*. A BIF on scheduler A
that wants to mutate a process on scheduler B does **not** reach across;
it enqueues a `CrossSchedSignal` onto B's inbox and B applies it under
B's `&mut`. This is the single rule that keeps the whole design lock-
free on the process tables, and it is exactly OTP's signal model (you
do not poke another scheduler's process; you send it a signal).

## Reduction accounting and preemption

### The interpreter already preempts mid-run -- correctly

The mandate flags "JIT Tier 1 has no yield-safe suspension points." True,
but the **interpreter does**, and the interpreter is the multi-scheduler
execution path at v0.6. `Dispatcher::run()` checks
`LatencyPolicy::should_yield(fcalls)` at every call boundary
(`dreamvm-interp/src/lib.rs:716`, `fcalls <= 0`) and returns
`InterpError::Yielded { resume_ip }`; the run loop re-enqueues at the
priority-class tail (`run_loop/mod.rs:1091`). This is BEAM's cooperative
model, faithfully. Multi-scheduler does not change preemption -- it
changes *which thread* runs the next slot. Each scheduler thread runs
the identical slot state machine. **Preemption is per-thread and
unchanged.**

The JIT-Tier-1 preemption gap stays a JIT concern (backlog "Mid-run
preemption"): the JIT path is not on the multi-scheduler critical path
because the interpreter carries the headline workloads (ring, spawn,
sieve). When Tier 1 grows yield-safe suspension points, it slots into the
same `Yielded` machinery the interpreter already uses. Multi-scheduler
does not block on it, and it does not block multi-scheduler.

### `fcalls` budget reset (OTP-correct) and boundary-op overshoot (R4)

DREAM resets `fcalls = SLOT_BUDGET` at every slot entry. **Verified
against OTP source, this is correct, not a divergence:** OTP refreshes
the per-process budget to a full `context_reds` on *every* schedule-in
(`erl_process.c:10183`, immediately after picking the process from the
run queue: `reds = context_reds; ... p->fcalls = reds`). OTP does *not*
carry the remaining count forward across a normal yield/reschedule. The
"carries the watermark forward" framing was a misread: `beam_common.c:198`
(`c_p->fcalls = CONTEXT_REDS`) is the process-*init* set, and the
scheduler-level `function_calls` atomic (the `ERTS_CHECK_TIME_REDS` /
`fcalls > 2*context_reds` cadence in `erl_process.c:9692,9947`) drives the
`check_io` poll cadence, not per-process budget carry. The per-slot reset
stays as-is.

The *genuine* R4 divergence was reduction **accounting** of the boundary
op. The last instruction or BIF of a slot can charge more than the
remaining `fcalls`, so `fcalls` ends negative (`saturating_sub`). DREAM
tallied `SLOT_BUDGET - max(0, fcalls)`, silently dropping that overshoot.
OTP counts it: at schedule-out `actual_reds = context_reds - reds` where
the leftover `reds` may be negative, so `actual_reds > context_reds`
(`erl_process.c:10437`). R4 removes the `.max(0)` clamp (widening the
subtraction to `i64` so a negative `fcalls` carries the overshoot into
`Process.reductions`). It is N-independent: the accounting is wrong at
N=1 too, and `statistics(reductions)` (the VM-total summed across the
single table at N=1) inherits the corrected per-process count. N=1
byte-identical for the real-`.beam`-fixture suite (no fixture asserts
exact reduction magnitudes).

### Reduction reporting stays per-process

`process_info(Pid, reductions)` accumulates `SLOT_BUDGET - fcalls` into
`Process.reductions` at slot end (`run_loop/mod.rs:423`). This is per-
process state in the owning scheduler's table; multi-scheduler does not
change it. `erlang:statistics(reductions)` (VM-total) becomes a sum
across schedulers -- a shared `AtomicU64` per scheduler summed on read,
or accumulated into one atomic. Small, additive, lands with the
`system_info` wiring in the flip chunk.

## Idle, parking, and wakeup under N schedulers

Today a single idle scheduler parks via `park_until_next_timer` /
`park_for_io` (a `tokio::select!` on `Notify` + a bounded sleep,
`run_loop/mod.rs:1471,1536`). Note these *do* use `handle.block_on` --
**which is legal here because the scheduler is idle, not mid-slot**: the
`block_on` ban is about not blocking *inside a BIF while a process is
running*; an idle scheduler with an empty run queue blocking on "wake me
when work arrives" is exactly OTP's `scheduler_wait`
(`erl_process.c:3452`).

Under N schedulers the idle protocol gains one step: **before parking,
try to steal** (steal-on-idle, above). The park condition becomes "my
run queue is empty AND no sibling has stealable work AND no timer/IO is
imminent." The wake sources are: (1) a cross-scheduler signal arrives on
my inbox (`Notify`); (2) a sibling pushes work I can steal (a sibling
that enqueues onto an over-full queue pokes idle siblings -- OTP's
`wakeup_other` / `erts_sched_poke`, `erl_process.c:5564+`); (3) a timer
deadline; (4) port/dist IO `Notify`. A `wake-on-steal-available` poke
(an `AtomicUsize` "number of idle schedulers" + a shared `Notify` or a
per-scheduler unpark handle) is the OTP-faithful wakeup-other mechanism,
sized down: when a scheduler's queue depth crosses a threshold and idle
schedulers exist, poke one. Conservative first cut: a bounded park
timeout (the existing 10ms cap) means a missed poke costs at most one
park interval of latency, never a hang -- so the poke is a latency
optimisation, not a correctness requirement, and can land incrementally.

## loom concurrency-test DoD

`loom` exhaustively explores thread interleavings for the lock-free
seams. The backlog names loom harnesses as a DoD on every multi-
scheduler chunk (`backlog.md:908`). Concretely, loom models (each a
`#[cfg(loom)]` test compiled against `loom::sync` / `loom::thread`):

1. **Cross-scheduler MPSC inbox.** (LANDED, R1.) Two producer threads
   (schedulers A, B) push `CrossSchedSignal`s to consumer scheduler C's
   inbox while C drains. Assert: no lost signal, no double-delivery, and
   **per-sender FIFO** (A's signals arrive at C in A's send order; same
   for B). This is the BEAM message-ordering invariant under concurrency.
   Shipped as `dreamvm-resources/tests/loom_cross_sched_inbox.rs`
   against `Channel<CrossSchedSignal>` (the transport lives in
   `dreamvm-resources` so it is loom-buildable; see R1 below).
2. **Work-stealing deque.** Owner pushes/pops one end while a thief
   steals the other. Assert: every pushed task is dequeued exactly once
   (no loss, no duplication) across all interleavings. The intent was a
   harness over the *integration* -- the `PriorityQueue`-over-`Worker`
   wrapper + the `in_queue` membership-set interaction.
   **NOT MEANINGFULLY CONSTRUCTIBLE -- declined for a structural reason
   (2026-06-28 code audit).** Two facts collapse it: (a) crossbeam-deque
   ships its OWN loom suite, and its `Worker`/`Stealer` use real
   (non-loom) atomics, so a DREAM loom test cannot explore the push/pop/
   steal interleavings -- that race is verified upstream, not here; and
   (b) the `in_queue` membership set (`Pool::in_queue: HashSet<ErlPid>`)
   is **owner-exclusive** -- every mutation is `&mut self` on the owner
   scheduler thread. By explicit design (`pool.rs` ~199-218) a `steal`
   takes the deque token lock-free and CANNOT reach the `&mut` mirror, so
   it never mutates `in_queue`; the resulting deque/mirror desync is
   reconciled SINGLE-THREADED by the owner at its slot boundary (the
   `running ⊆ in_queue` invariant). So there is no DREAM-side concurrent
   shared-memory race for loom to model -- a harness here would either
   re-test crossbeam (redundant) or assert a single-threaded invariant
   (trivial). Same category as #3/#4/#5/#6 below.
3. **`DistInboxRouter` sharding.** Concurrent `route()` from dist
   threads to N shards; assert each event lands in exactly the shard
   owning its target pid, and `NodeDown` reaches all shards. **DEFERRED
   with the dist N-shard fan-out (R6 follow-on):** at R6 the distributed
   daemon path stays N=1 (one shard), and the cross-*scheduler* send uses
   the `ProcessTable` outbox, not the `DistInboxRouter`. `route` would
   need pid-affinity sharding (`pid.id() % N`) implemented before this
   harness models real behaviour; it lands with the N-shard cross-node
   fan-out, which has no consumer at R6.
4. **`PortTable` `data_notify` + drain race.** A tokio reader fires
   `notify_one` concurrently with the owning scheduler arming
   `notified()`; assert no missed wakeup (the permit-store semantics).
   Deferred with the `PortTable` multi-scheduler work (ports pin to their
   owner at v0.6; R5 note).
5. **`AsyncBifVmState` per-thread isolation.** Two threads each install
   their own `Arc<AsyncBifVmState>`, stamp distinct pids, read back;
   assert no cross-contamination. **Correct by construction + exercised
   end-to-end:** the isolation comes from the per-thread `thread_local!`
   `CURRENT_VM_STATE` + a distinct `Arc` per scheduler -- there is *no*
   shared mutable state between scheduler threads to model (each loom
   thread has its own thread-local and its own `Arc`), so a loom harness
   would assert a trivially-correct invariant. The real-thread stress test
   (4 threads, each a scheduler running its own slot with its own VM state)
   exercises it under genuine concurrency with zero cross-contamination
   across 3600 deliveries; a loom-cfg rework of `async_bif.rs`'s
   poisoning-aware `RwLock` API earns nothing it does not already have.
6. **Migration FIFO flush.** Model the "S sends to R, S migrates, S
   sends to R again" reorder hazard; assert the pre-migration flush
   makes the two sends observe FIFO at R. **DEFERRED with cross-table
   migration (R6 follow-on):** R6 does not migrate processes between
   tables (the steal path's record-migration is the documented follow-on),
   so there is no migration-flush code path to model yet. The
   no-migration per-sender FIFO (a single sender on one scheduler routing
   to one receiver) IS loom-proven by harness #1 + the R6
   concurrent-drain model.

**R6 concurrent-drain model (LANDED).** A second scenario in harness #1's
file (`r6_concurrent_drain_against_two_routers_loses_nothing`) models the
R6 hot path: two sibling schedulers concurrently route a signal onto a
third's inbox while the owner drains on its OWN loom thread (the `run_one`
drain), so loom explores the consumer-drain interleaving against the
producer pushes -- the exact concurrency the real-thread stress test runs.
No loss, no duplication across every interleaving.

Each multi-scheduler chunk that touches a seam ships its loom harness in
the same commit. The harness template is the existing
`dreamvm-process` / `dreamvm-resources` test style. loom runs under a
dedicated cfg so it does not slow the normal `cargo test`.

## Implementation roadmap

The decomposition (chunks 1-8) is the prerequisite and is *not* re-listed
here. This roadmap is the **runtime program after decomposition chunk 8
lands** (`env: Arc<Environment>`, still single-scheduler). Each chunk is
one cohesive commit reaching a DoD with `just gate` green; **every chunk
through R5 keeps the system single-scheduler-equivalent (N defaults to 1)
so the real-`.beam`-fixture suite gates each step**; R6 is the N>1 flip.

### R1: pid -> scheduler routing + the cross-scheduler signal type -- LANDED

Introduce `SchedulerId`, the `CrossSchedSignal` enum (Send message,
link/monitor/exit signal, etc.), and the pid-home routing function
(home-scheduler encoded at spawn; `dashmap`/sharded override reserved for
migration but not yet used). No threads yet -- N=1, so every route
resolves to "self" and stays on the existing fast path. Pure additive
plumbing.
DoD: routing function + `CrossSchedSignal` exist; `bif_send` consults
routing and falls through to local `self.table.send` for self-owned
pids (the only case at N=1); suite green; loom harness #1 (inbox) lands
against a `Channel<CrossSchedSignal>` even though only one scheduler
exists.
Commit: `feat(sched): pid-home routing + CrossSchedSignal (multi-sched R1)`.

**Landed shape (R1).** `SchedulerId` already existed (decomposition chunk
8); R1 builds on it. The routing *function* `home_scheduler(&Pid) ->
SchedulerId` lives in `dreamvm-sched` (`src/routing.rs`); at N=1 it returns
`SchedulerId::FIRST` for every pid (the home-from-pid encoding + the
migration override are reserved for R6, where threads + work-stealing make
them load-bearing). The `CrossSchedSignal` enum + the `Channel<T>` MPSC
transport live in `dreamvm-resources` (`src/cross_sched.rs`), the sans-io
layer-5 home of the analogous `DistEvent`/`DistInbox` cross-thread
primitives; `dreamvm-sched::routing` re-exports them so callers see one
routing surface. **Why not `dreamvm-sched` for the transport:** the sched
crate transitively depends on `tokio::net`, which is `#![cfg(not(loom))]`,
so the crate cannot compile under `--cfg loom`; placing the transport in
the tokio-free `dreamvm-resources` keeps loom harness #1 buildable. The
harness (`tests/loom_cross_sched_inbox.rs` in `dreamvm-resources`) models
two producers + a concurrent consumer over `Channel<CrossSchedSignal>` and
asserts no-loss/no-dup + per-sender FIFO. `bif_send`'s routing consultation
is the layer-6 `ProcessTable::home_is_local` predicate (the L6 face of
`home_scheduler`): a self-owned pid falls through to the existing
`deliver_send` fast path; the cross-scheduler arm is the reserved R2 seam
(unreachable at N=1). Behaviour is byte-identical at N=1.

### R2: per-scheduler MPSC inbox + slot-boundary drain -- LANDED

Add `SchedulerInbox` to `SchedulerIo` (rx) and a `Sender` registry.
Generalise the dist-inbox drain pattern: a new `drain_scheduler_inbox`
in the `run_one` prologue (ordered with `drain_dist_inbox`) applies each
`CrossSchedSignal` into the local table/mailbox and wakes parked
targets. At N=1 the inbox is always empty (self-sends took the fast
path), so behaviour is byte-identical.
DoD: inbox drained every slot; cross-scheduler send routes through it
for non-self pids (exercised by a constructed two-table unit test that
stands up two scheduler inboxes without real threads); suite green;
loom harness #1 asserts FIFO + no-loss.
Commit: `feat(sched): per-scheduler signal inbox + drain (multi-sched R2)`.

**Landed shape (R2).** The inbox is a `Channel<CrossSchedSignal>` pair on
`SchedulerIo` (`sched_inbox_tx`/`sched_inbox_rx`) plus a
`sched_inbox_notify` (`Arc<Notify>`, the idle-wake mirror of
`dist_inbox_notify`). `Scheduler::cross_sched_inbox_sender()` /
`cross_sched_inbox_notify()` expose the producer half + wake signal; the
N>1 flip (R6) collects every scheduler's sender into the routing registry.
`drain_scheduler_inbox` runs in the `run_one` prologue ordered after
`drain_host_ops` (so: dist inbox -> host ops -> scheduler inbox -> dequeue);
`apply_cross_sched_signal` maps each variant onto the same `ProcessTable`
primitive its in-scheduler `Signal` / cross-node `DistEvent` analogue uses
(`Send` -> `table.send` + `pending_wakeups`;
`Link`/`Unlink`/`Monitor`/`Demonitor`/`MonitorDown`/`Exit`/`GroupLeader`
-> the matching `Signal::*` push + wakeup, the raw-`Term` `Exit` reason
converted to `ExitReason` at the drain site via `term_to_exit_reason_sched`
-- exactly the dist Exit path's conversion). The **`Sender` registry** is a
`CrossSchedOutbox` on `ProcessTable` (it is the table that `bif_send`'s
`route_send` already holds): `install_cross_sched_outbox(home, senders,
home_of)` wires the per-scheduler sender vector + a pid-home resolver
(the resolver is a boxed `Fn` so the home-from-pid encoding reserved for R6
and the L7 `SchedulerId` numbering stay out of L6 -- the outbox speaks flat
`0..senders.len()` indices). `route_send`'s non-self arm calls
`ProcessTable::try_route_cross_sched`, which enqueues a
`CrossSchedSignal::Send` onto the home sibling's inbox and returns `true`
(so the message is not also delivered locally). **At N=1 the VM installs no
outbox** (there is no sibling to route to), so `home_is_local` is the pure
node check from R1, the cross-scheduler arm is never taken, and the inbox
is always empty -- the real-`.beam`-fixture suite is unchanged. The
non-self arm is exercised only by the constructed two-table unit test
(`dreamvm-process::table::tests::cross_scheduler_send_routes_through_sibling_inbox`):
two `ProcessTable`s on the same node, A's outbox homes a B-spawned pid on
index 1, the send routes onto B's inbox channel (not A's table), and after
B drains + applies the `Send` the message lands in B's mailbox with a
queued wakeup. Loom harness #1 (the R1 `Channel<CrossSchedSignal>` FIFO +
no-loss model) is unchanged and stays green (R2 added no transport code).

### R3: work-stealing run-queue backing -- LANDED

Swap `PriorityQueue`'s per-level backing from `VecDeque` to
`crossbeam_deque::Worker`, expose per-scheduler `Stealer` handles. Add a
`steal_batch_from` method (unused at N=1). The owner push/pop path is
unchanged in behaviour; the `Stealer` is dormant until R6.
DoD: run queue backed by Chase-Lev deques; owner-side FIFO-within-
priority preserved (the existing `enqueue`/`enqueue_front`/`dequeue`
semantics, verified by the existing `pool.rs` tests); suite green; loom
harness #2 (steal vs pop) lands.
Commit: `feat(sched): Chase-Lev work-stealing run queue (multi-sched R3)`.

**Landed shape (R3).** Each of the three lanes of `PriorityQueue` (`max`,
`high`, and the merged `normal`/`low`) is a `crossbeam_deque::Worker`
constructed `new_fifo`. The `new_fifo` flavor is the load-bearing choice: it
gives the **owner** `Worker::push` = `VecDeque::push_back` (append to the back)
and owner `Worker::pop` = `VecDeque::pop_front` (take from the front), so every
owner-side path is byte-identical to the prior `VecDeque`. `enqueue` -> `push`;
`max`/`high` `dequeue` -> `pop`; the Normal/Low fairness rotation -> `pop` the
front, decrement its `schedule_count`, and either `push` it back (rotate, when
`schedule_count > 0` and another entry remains) or return it -- the exact
`pop_front` + optional `push_back` rotation the `VecDeque` did, with the
`more_behind` test read *after* the pop (`!is_empty()`) instead of *before*
(`len > 1`), an equivalent predicate. The 16 existing `queue` unit tests pass
unchanged; a new `fifo_backing_preserves_rotation_order_low_behind_normal`
pins the `new_fifo`-vs-`new_lifo` decision (a LIFO backing would invert
dequeue order and fail it). The two operations a Chase-Lev `Worker` cannot
express -- `enqueue_front` (`push_front`, spawn-intent drain) and
`remove_by_pid` (`retain`, process exit) -- are owner-side `drain_to_vec` +
rewrite + re-`push` helpers: O(n), off the hot path, order-preserving, run
entirely under the owner's `&mut self` so the steal end never sees a partial
rebuild. Per-level `Stealer` handles live in `StealHandles { max, high, normal
}` (each `Send + Sync + Clone`), held by the `PriorityQueue` and cloned out via
`PriorityQueue::stealers()` (and `Pool::stealers()` for the R6 seam). They are
**dormant at N=1** -- created and held, never consulted. No `steal_batch_from`
helper landed: the R6 steal-on-idle policy (probe siblings, prefer the victim's
lower-priority lane) is the natural home for the batch logic, and adding a
single-caller method now with no consumer would be the premature abstraction
the simplicity doctrine warns against; the per-lane `Stealer`s are the seam R6
builds on. `crossbeam-deque` becomes a direct dep of `dreamvm-sched` (promoted
from transitive); it is a leaf external crate, so `cargo xtask check-layers`
stays green, and the `unsafe` + concurrency-test evidence live in the audited
upstream (ADR 0009 satisfied). The `Worker`/`Stealer` integration (no-loss /
no-duplication across concurrent owner-`pop` vs sibling-`steal`) is exercised
by a real-thread test (`worker_steal_vs_pop_loses_nothing_and_duplicates_nothing`,
16 runs x 2000 pids) rather than the planned loom harness #2:
`dreamvm-sched` transitively depends on `tokio::net` (`#![cfg(not(loom))]`) and
so cannot build under `--cfg loom` (the same constraint that put the R1/R2
cross-scheduler transport + its loom harness in `dreamvm-resources`).
crossbeam-deque ships its own loom suite for the deque internals, so the
DREAM-side test asserts the *integration* invariant directly with real threads.

### R4: `fcalls` boundary-op overshoot accounting (parallel track, N-independent) -- LANDED

Count the boundary op's reduction overshoot into the per-process tally
instead of clamping it at `SLOT_BUDGET`, matching OTP's schedule-out
accounting. Independent of thread count; fixes an accounting divergence
present at N=1.
DoD: a slot whose boundary op overshoots reports `> SLOT_BUDGET`
reductions (OTP-faithful); the per-slot budget reset stays (verified
OTP-correct, see "`fcalls` budget reset" above); N=1 byte-identical for
the real-`.beam`-fixture suite.
Commit: `feat(sched): fcalls carry-forward (multi-sched R4)`.

**Landed shape (R4).** The fix is a single accounting site in
`run_loop/mod.rs`: `spent = (SLOT_BUDGET as i64 - fcalls as i64).max(0)
as u64` (was `(SLOT_BUDGET - fcalls.max(0)) as u64`). Widening to `i64`
lets a negative `fcalls` (the overshoot) widen the spend past the budget
rather than being clamped to zero. **No change to the per-slot reset** --
that was already OTP-correct (above). The investigation reversed the
ADR/scope-doc "OTP carries the budget forward" claim: OTP refreshes to a
full `context_reds` per schedule-in (`erl_process.c:10183`), so DREAM's
reset matches; the only real gap was the overshoot clamp. Pinned by
`dreamvm-sched::tests::boundary_op_overshoot_is_counted_in_reductions_r4`
(a real cost-2-BIF `os:timestamp` loop whose per-iteration cost (6) does
not divide `SLOT_BUDGET` (4000), so the boundary falls on the BIF charge,
driving `fcalls` to -2 and reds to 4002; the test fails under the old
`.max(0)` clamp). The planned "fairness micro-fixture / K3 reduction-cost
oracle" stays a follow-on: it needs the differential signal/scheduling
oracle harness (a separate K3 chunk), and the overshoot fix is a
strict, locally-provable arithmetic correction that the unit test
nails without it.

### R5: shared halt cell + runtime scheduler count -- LANDED

The VM-global concerns that need cross-scheduler coordination but are
still exercisable at N=1: a shared halt trigger (decomposition H7) and
the `erlang:system_info(schedulers/...)` count reading a runtime source
so the R6 flip changes it in one place.
DoD: halt cell shared + polled; `system_info` reports the runtime
scheduler count (=1 now); suite green incl. the `init:stop` /
`erlang:halt` halt-drain tests; N=1 byte-identical.
Commit: `feat(sched): shared halt cell + runtime scheduler count (multi-sched R5)`.

**Landed shape (R5).** `Environment::halt_cell` is a `SharedHaltCell`
(an `AtomicI64`; sentinel `i64::MIN` = unset, halt codes are `i32` so
reboot `-1` and the whole `i32` range round-trip without colliding the
sentinel). The scheduler that observes a local halt request (the existing
`pending_halt` path from `init:stop` / `init:reboot` / `erlang:halt`)
publishes the code into the cell first-writer-wins; every scheduler polls
the cell in a *minimal* slot-entry prologue (deliberately distinct from
the cross-scheduler signal-inbox drain that O4a owns and from the
post-slot `pending_halt` arming) and arms a local `HaltDrain` if it has no
halt activity of its own. At N>1 a sibling's halt thus winds the whole VM
down. **N=1 byte-identical:** the publishing scheduler already armed its
own drain via the existing `pending_halt` path before its poll runs next
slot, so the poll short-circuits on `halt_drain.is_none()`; the four
existing real-`.beam` halt-drain tests pass unchanged, plus a new
`shared_halt_cell_poll_surfaces_halt_without_local_pending` (a compiled
`spinner_loop` that never empties the run queue; a halt published *only*
into the cell via `Scheduler::request_global_halt` surfaces
`HaltRequested` through the poll + backstop -- the sibling-observation
contract). `Environment::scheduler_count` is an `AtomicU32` (=1), the
single source each slot copies into `ProcessBifCtx::scheduler_info`, so
`system_info(schedulers / schedulers_online)` reads the live value;
`Scheduler::set_scheduler_count(n)` is the one place R6 flips.
`smp_support` derives `scheduler_count > 1`. **Flagged OTP divergence:**
OTP returns `am_true` for `smp_support` UNCONDITIONALLY since OTP 21
(`erl_bif_info.c:3249`); DREAM keeps it count-derived through R5 for N=1
byte-identical behaviour and flips to OTP-truth (always-true, with
`multi_scheduling -> enabled`) at R6. `resume_completed_traps` /
`expire_timers` already operate on `self.table` (per-scheduler once tables
split at R6) -- no change needed, confirmed by inspection. The
`statistics(reductions)` cross-scheduler sum is deferred to R6: at N=1 the
single table's per-process `reductions` (corrected by R4) is already the
VM total summed on read; the multi-table sum is only meaningful once R6
creates sibling tables. loom harness #4 (port notify) likewise lands with
R6's `PortTable` work -- `dreamvm-sched` cannot build under `--cfg loom`
(its transitive `tokio::net` dep is `#![cfg(not(loom))]`), the same
constraint that kept R1/R2's loom harness in `dreamvm-resources`; the
halt cell is a plain atomic latch whose first-writer-wins + round-trip
semantics the unit tests cover directly.

### R6: the N>1 flip -- spawn N threads, wire stealing + pokes -- LANDED

The cardinality change. The daemon spawns `N = +S` scheduler threads
(generalising `drive_scheduler_until_signal`'s single
`std::thread::spawn`), each with a `BEAM_INTERP_STACK_SIZE` stack,
`Handle::enter()`d into the tokio runtime, each owning a `Scheduler`
with a distinct `SchedulerId`, all cloning the one `Arc<Environment>`.
Wire steal-on-idle (probe siblings' `Stealer`s before parking) and the
`wakeup_other` poke (`AtomicUsize` idle count + unpark). Spawn placement
= spawning scheduler's queue. `DistInboxRouter` gets N shards.
DoD: N scheduler threads run; ring/spawn/sieve workloads distribute
across cores (a multi-core throughput measurement shows scaling toward
the 1.5x-of-C-BEAM bar); the full acceptance + dist + Phoenix suites
green under N>1; loom harnesses #3, #5, #6 land; differential oracle
(scheduling-fairness, when the fixture exists) green.
Commit: `feat(sched): N-scheduler thread spawn + work-stealing runtime (multi-sched R6)`.

**Landed shape (R6).** The cardinality flip lands as
[`SchedulerSet`](../../crates/dreamvm-sched/src/scheduler_set.rs) +
[`Scheduler::new_sibling`]. `SchedulerSet::build(primary, N)` constructs
`N` sibling schedulers over the **one** `Arc<Environment>` the primary
holds (atoms, frozen BIF tables, ETS, code server, persistent terms, VM
registries, the halt cell, the scheduler-count -- all shared by
`Arc::clone`), sharing the one `Arc<PidGenerator>` so every minted pid is
globally unique across the N tables. Each sibling owns a distinct
`ProcessTable` / `Pool` / `SchedulerIo` and a distinct `SchedulerId(1..=N)`.
`build` (i) calls `set_scheduler_count(N)` (R5 seam) so
`system_info(schedulers / schedulers_online)` reports `N`, (ii) collects
every scheduler's `cross_sched_inbox_sender()` + `cross_sched_inbox_notify()`
+ `Pool::stealers()` (R3) into the routing registry, and (iii) installs the
cross-scheduler outbox (R2 `install_cross_sched_outbox`) on every
scheduler's `ProcessTable` with the home resolver. **N=1 installs no outbox**
(no sibling to route to), so `home_is_local` stays the pure node check, the
inbox stays empty, and the runtime is byte-identical to the pre-R6 single
scheduler -- the deterministic real-`.beam`-fixture suite is unchanged.

**Default N.** `N = +S` (config `scheduler_count`), **defaulting to 1**.
OTP defaults `+S` to the logical-core count; DREAM defaults to 1 so the
deterministic suite stays single-scheduler unless an operator opts into
N>1 with `+S`. The runtime honors `+S` truthfully:
`erlang:system_info(schedulers)` returns the live count, and the
non-distributed daemon spawns that many real OS threads.

**Runtime facts flipped at N>1 (OTP-cited).** `smp_support` is now
OTP-truth: **unconditionally `true`** (`erl_bif_info.c:3249`,
`BIF_RET(am_true)` with no count guard -- SMP mandatory since OTP 21),
replacing R1-R5's count-derived `scheduler_count > 1`. `multi_scheduling`
(`system_info`) already returned `enabled` unconditionally (matching OTP's
not-blocked default, `erl_bif_info.c:2790`). `system_info(schedulers /
schedulers_online)` reads the live `Environment::scheduler_count` (= N).
`statistics(reductions)` stays the existing monotonic time-proxy in the
interp core (N-independent; it never read the process tables); the true
cross-table reduction sum is a follow-on needing the interp to reach all N
tables (a cross-lane interp-core change).

**Daemon N-thread spawn.** `drive_scheduler_until_signal(scheduler, N,
shutdown_time)` builds the `SchedulerSet` from the booted primary and, at
N>1, spawns one OS thread per sibling (`dreamvm-scheduler-{2..N}`,
`BEAM_INTERP_STACK_SIZE` stack, `Handle::enter()`d), each running a minimal
`run_one` loop that drains its cross-scheduler inbox every slot and parks on
`park_for_io` (which now also wakes on the cross-scheduler inbox notify)
when idle. The **primary** (index 0, holding the AC + boot fixtures) remains
the authoritative shutdown/halt coordinator; siblings wind down via the
shared halt cell (R5) + the `stop` flag, and are detached (not joined) like
the primary so a wedged sibling cannot hang shutdown. At N=1 no sibling
thread is spawned -- the existing single-thread path is byte-identical. The
**distributed** daemon path (`run_until_signal`) stays N=1; the
`DistInboxRouter` N-shard fan-out for cross-node events at N>1 is a
documented follow-on (no consumer at R6 -- the cross-*scheduler* send uses
the table outbox, a separate mechanism).

**Cross-thread delivery proven.** The real-thread stress test
(`tests/multi_scheduler_stress.rs`: 4 schedulers, 4 OS threads, 24
receivers, 3600 cross-thread messages) asserts the design's acceptance
invariants directly -- no loss, no duplication, per-sender FIFO, no deadlock
-- across real threads. The cross-scheduler inbox transport is also
loom-proven (`dreamvm-resources/tests/loom_cross_sched_inbox.rs`: harness #1
plus an R6 concurrent-drain-vs-routers model, both green under
`--cfg loom`).

**Work-stealing / migration is the scoped follow-on.** The R3 `Stealer`
seam is wired and reachable (`SchedulerSet::sibling_stealers`), but
**cross-table process migration is deferred** (ADR 0014 "After R6"). A
stolen run-queue entry is only a pid; the process's `Task` (interp state) +
`Process` (heap/mailbox) live in the victim scheduler's table, so a coherent
steal must *migrate the records* -- OTP's `check_balance` / proxy subsystem,
large and gated on a fairness oracle. R6 distributes load by **placement**:
independent process trees seeded across schedulers (the home resolver agrees
with where processes live). BEAM-initiated `spawn` placement stays local
(re-homing a freshly-created child is the same migration), also a documented
follow-on with the steal-on-idle trigger. The home-by-pid-id resolver
(`pid.id() % N`, the `DistInboxRouter`-documented function) is the production
default; the explicit-resolver variant (`build_with_home_of`) lets a caller
that places by an explicit policy (the stress test) supply a matching
resolver.

[`Scheduler::new_sibling`]: ../../crates/dreamvm-sched/src/lib.rs

#### Serving scale-out: FIFO-safe migration (ADR 0022 follow-through, 2026-07-03)

Serving load runs steal-OFF today (`experiments/serving-multisched-stall.md`):
migrating a connection handler was unsafe, so the serve loop carves itself out of
steal and sits at the S1 dispatch floor. The blocker was a per-sender-FIFO
correctness cliff, and the mechanism that closes it is now identified, wired for
the message path, and loom-proven.

**The gap (single visibility point).** ADR 0022 decouples delivery from placement
via a migration-stable `Arc<InboxProducer>` per process (the `InboxDirectory`
addressing map) plus a single consumer-side `ingest` fold. Point 4 of that ADR --
"no second delivery path" -- is CORRECTNESS-CRITICAL and applies to
**same-scheduler** sends too (the B.3 refinement). It was NOT enforced: a resident
same-scheduler send took `ProcessTable::deliver_to_local_pid_routed`'s direct-push
arm (`send_with_token` -> `push_with_token`) WITHOUT first folding the producer. So
a sender that reached the receiver cross-scheduler (staged an un-ingested entry in
the producer) and then became **co-resident** via migration would have its later
same-scheduler send direct-pushed AHEAD of the earlier staged entry -- the next
`ingest` folds the older one behind the newer, reordering that sender's stream.
This is a per-sender FIFO break across a co-residency-flip migration (BEAM-compat
non-negotiable), and is the reorder class behind the misrouted gen_call replies in
the serving stall.

**The mechanism (ingest-before-push).** Route EVERY delivery through the
migration-stable producer with ONE visibility point. For the resident push, that
means folding the producer (`ingest`) BEFORE the direct push, so the new local
entry lands strictly after anything already staged -- one ordered queue, one
consumer, regardless of how the pair's residency flipped mid-stream. Gated on a
directory being installed (`inbox_directory.is_some()`, i.e. N>1); at `+S 1` no
producer is ever staged into, so the path is byte-identical (`ingest`'s
`take_staged` is one relaxed atomic load on the nothing-staged fast path).

**Landed vs owed (2026-07-03):**
- LANDED: the producer + `ingest` fold, the `InboxDirectory`, cross-scheduler
  staging, the migrated-away delivery-loss reroute, the migration handoff
  (`pack_for_migration` / `install_migrated` re-publishing the directory).
- LANDED (message path): the ingest-before-push in `deliver_to_local_pid_routed`
  (the single site all local `!` / `send/2` / registered-name sends funnel
  through), with a failing-test-first regression
  (`resident_send_folds_staged_producer_first_preserving_sender_fifo` in
  `dreamvm-process`: mailbox `[2,1]` pre-fix -> `[1,2]` post-fix) and the loom
  DoD-#6 harness in the decoupled model
  (`loom_decoupled_inbox::coresidency_flip_*`, plus a negative control pinning the
  reorder the fold closes).
- LANDED (signal path): the same ingest-before-push at every resident
  signal-delivery site that enqueues into a DIFFERENT target's inbox -- the
  exit-walk link-EXIT propagation + monitor-DOWN (`table.rs`) and the link / unlink
  / exit-2 BIFs (`dreamvm-bif-erlang/process.rs`), N>1-gated via
  `ProcessTable::inbox_directory_installed()`. Signals share the per-sender-pair
  FIFO stream with messages in BEAM, and `push_signal` appends a non-kill signal
  to the SAME arrival-ordered deque tail messages use, so the fold keeps a staged
  message ahead of a later signal (`['m','s']`, never `['s','m']`). Proven by a
  table-level exit-walk regression (teeth-checked), deterministic model tests, and
  a mixed message+signal loom scenario. NOT hazards (left untouched): live-local
  link/unlink/monitor/demonitor are synchronous set bookkeeping (no inbox signal);
  `group_leader/2` local is a field write; a direct KILL is exempt (high-priority
  preempt lane).
- OWED: a hot-path optimization (the resident sites pay a second `processes`
  lookup inside `ingest` -- fold it into the existing lookup) and socket-follow on
  migration (a separate strand; see below).

**Serving steal-ON is FLIPPED + measured (2026-07-05).** The last correctness bug was
a spurious `noproc` DOWN for a live migrated `{alias,demonitor}` monitor target (monitor
routing trusted the pure `id%N` resolver over the inbox directory -- HOP 15); fixed by
directory-authoritative monitor routing. `serving_steal_enabled()` defaults ON, the
saturation gate is a permanent regression guard (5/5), and the +S serving scale-out was
measured: 1584 -> 7562 rt/s at +S4 (4.77x off the +S1 floor), 0 errors +S{1,4,8}. The
FIFO correctness (loom + the table-level regression + the mnesia contended-txn cross-
scheduler differential) was proven first. See `experiments/serving-multisched-stall.md`
(the full 15-hop narrative) + `perf/runs/serving-scaleout-2026-07-05.md` (the curve).

### After R6: scoped follow-ons (deferred with triggers)

- **Periodic rebalance** beyond steal-on-idle. Trigger: a fairness
  oracle shows a slow-producer/fast-consumer topology starves under
  steal-only.
- **Port migration** (decomposition H6). Trigger: a workload pins too
  much work to one scheduler via port ownership. Until then ports pin
  their owner to its scheduler (non-stealable).
- **Dirty schedulers** (the (c)-hybrid home). Trigger: NIF ABI lands.
- **JIT Tier 1 yield-safe suspension points.** Trigger: JIT becomes a
  headline-workload execution path. The interpreter carries v0.6.

## Correctness / BEAM-compat invariants (the acceptance bar)

Hold at every chunk; the real-`.beam`-fixture suite is the gate (ADR
0008, no silent drift):

1. **Atom/code/ETS identity across schedulers.** One `Arc<AtomTable>`,
   one code index, per-table ETS locks -- all from the decomposition.
   An atom/module/table seen on scheduler A is identical on B.
2. **Per-sender FIFO message order**, including across migration (the
   pre-migration flush). Loom-proven.
3. **A process lives in exactly one scheduler's table.** All `&mut
   Process` runs on its owner; cross-scheduler effects go through the
   inbox. No process-table lock; no shared mutable process state.
4. **Reduction-counted preemption is per-thread and unchanged.** The
   interpreter yields at `fcalls <= 0`; multi-scheduler only changes
   which thread runs the next slot.
5. **Trap futures never cross schedulers.** A `TrapWaiting` process
   does not migrate; its arming scheduler resumes it. The future is
   `Send` but only one scheduler ever polls it.
6. **Single-scheduler behaviour is byte-identical through R5.** N
   defaults to 1; every chunk before the flip is exercised at N=1 with
   the existing suite. R6 is the first cardinality change.

## Open questions (decide with data at R6)

1. **Steal batch size.** How many tasks to steal per idle-steal (1 vs a
   batch of `victim_len / 2`, OTP's `try_steal_task` steals a bounded
   batch). Default to half-the-victim (OTP-like); tune against the ring
   workload at R6.
2. **Tokio worker count vs scheduler count.** The tokio pool sizes I/O
   multiplexing, not BEAM execution. Start with a small fixed tokio
   pool (e.g. 2-4 workers) independent of `+S`; measure whether dist/IO-
   heavy workloads (Phoenix-under-load) need more. The daemon's current
   `worker_threads = CPU count` is likely oversized once BEAM execution
   moves off the tokio pool entirely.
3. **`statistics(reductions)` aggregation cost.** Per-scheduler atomic
   summed on read vs one shared atomic incremented per slot. Default to
   per-scheduler-summed (no hot-path shared write); revisit if read
   frequency dominates.
4. **`wakeup_other` aggressiveness.** When to poke an idle sibling
   (queue-depth threshold). Conservative first cut: rely on the bounded
   park timeout (a missed poke = one park interval of latency, never a
   hang); add proactive poking only if idle-latency shows up in a
   benchmark.

## Acceptance

Six runtime chunks (R1-R6) after decomposition chunk 8, one commit each,
`just gate` green per chunk and `just preflight` green at R6. R1-R5 keep
N=1 byte-identical behaviour (real-`.beam`-fixture suite is the gate);
R6 is the N>1 flip, gated additionally by a multi-core throughput
measurement toward the 1.5x-of-C-BEAM bar and the full acceptance / dist
/ Phoenix suites under N>1. Each seam ships its loom harness in the same
commit. The crate scope doc (`docs/crates/dreamvm-sched.md`) "Composition
pattern" + the multi-scheduler deferrals update at R6 once the field set
and the routing rule have settled.
