# 0014: Multi-scheduler runtime (N dedicated scheduler threads over a shared `Arc<Environment>`)

Status: Accepted and implemented for dedicated scheduler threads, shared VM
state, and queued cross-scheduler effects. Amended by ADR 0043 for the C3
process authority replacement. The split migration amendment is historical:
production now keeps each resident on its static admission home. ADR 0043's
owner-granted transfer remains a future replacement contract.
Date: 2026-06-12 (amended 2026-06-13 for migration ownership, 2026-07-16 for
named distribution, and 2026-08-08 by ADR 0043)

## ADR 0043 amendment

ADR 0043 retains this decision's dedicated scheduler threads, scheduler-local
mutation, reduction-counted fairness, owner-applied cross-thread effects, and
one-scheduler behavior. It supersedes the eventual C3 record, delivery, and
routing endpoint in decision points 3 and 4 and the record-level migration
amendment: production C3 joins PID admission, a stable `ArrivalCell`, one boxed
resident, one queue-membership authority, a non-cloneable `RunLease`, and
consuming owner-granted transfer.

Minting that lease consumes or withdraws the one queue-membership token; local
delivery cannot mutate a resident which remains queued. Owner-granted flight is
available only to movable residents. A thread-affine host or fiber attachment
stays with its final thread, which must terminalize and destroy it before exit;
generic scheduler recovery cannot operate or resurrect it. ADR 0043 also
replaces unrestricted child callbacks and raw substrate-query home routing with
typed generation-bound admission, inspection, effect, fanout, reply, and close
authority.

The separate per-scheduler `ProcessTable` and per-scheduler MPSC delivery point
remain current. The `Process` and `Task` handoff, thief-selected queue token,
and dynamic migration override were deleted. The remaining compatibility
override records only a resident's static non-base admission home and is
scrubbed at exit. ADR 0043's joined owner-granted transfer is not implemented.

## Context

When this decision was made, DREAM ran one BEAM scheduler. That prevented BEAM
work from using several cores and left large gaps in compute and message-
passing workloads. C BEAM has used SMP schedulers since R12 (2007); DREAM
needed several schedulers running concurrently to pursue compatibility and
performance parity.

The existing `Scheduler` / `Environment` / `ControllerSet` split made
`Environment` shareable as `Arc<Environment>` without changing scheduler
cardinality. This ADR decided the N-thread runtime, including ownership,
cross-scheduler delivery, shutdown, and balancing. The maintained architecture
is in `docs/design/scheduler/multi-scheduler-runtime.md`.

The decision space (from the maintainer mandate): (a) N dedicated OS
threads each running a scheduler loop, tokio as a separate async runtime
for trap futures; (b) tokio worker threads double as schedulers (each
BEAM process / scheduler loop is a tokio task); (c) a hybrid.

### The decisive facts (verified against source)

- **DREAM already ran option (a) at N=1.** The daemon
  drives `scheduler.run_one()` on a dedicated `std::thread::spawn`
  thread named `dreamvm-scheduler` (16 MiB stack,
  `dreamvm_sched::BEAM_INTERP_STACK_SIZE`), `Handle::enter()`d into a
  multi-thread tokio runtime, while tokio's workers run the mio I/O
  driver and spawned trap tasks
  (`crates/dreamvm-cli/src/daemon_cmd/serve.rs::drive_scheduler_until_signal`,
  the "Why the std::thread split (and not `block_in_place`)" comment:
  with the scheduler on the `block_on` thread, mio readiness never fired
  within the test budget; the dedicated-thread split works). `Scheduler`
  is therefore already `Send`: it crosses the thread boundary by value
  today.

- **The interpreter dispatch loop is synchronous and long-running.**
  `Dispatcher::run()` executes up to `LatencyPolicy::SLOT_BUDGET = 4000`
  reductions (`crates/dreamvm-interp/src/lib.rs:587`) per slot with no
  internal `.await`. C BEAM's `CONTEXT_REDS` is also `4000`
  (`OTP/erts/emulator/beam/erl_vm.h:53`). Running a
  4000-reduction synchronous burst as a tokio task is the "blocking the
  executor" anti-pattern; it would need `block_in_place`/`spawn_blocking`
  per slot, effectively option (a) with extra indirection.

- **Preemption is reduction-counted, and DREAM already implements it.**
  `LatencyPolicy::should_yield(fcalls) = fcalls <= 0`
  (`crates/dreamvm-interp/src/lib.rs:716`); the interpreter returns
  `InterpError::Yielded { resume_ip }` and the run loop re-enqueues
  (`run_loop/mod.rs:1091`). This is BEAM's cooperative model, faithful.
  Mapping it onto tokio's task-coop budget would create two independent
  preemption accountants; the reduction counter must stay the sole
  fairness authority for BEAM-compat.

- **Per-scheduler state is exactly OTP's `ErtsSchedulerData`.** OTP keeps
  `current_process`, `run_queue`, `reductions`, `virtual_reds` per
  scheduler, never shared (`erl_process.h:687`). DREAM's `pool` (run
  queue) + `table` (ProcessTable) + per-slot `fcalls` are the same
  shape. A thread-per-scheduler keeps them as plain owned fields with
  zero synchronisation; tokio-task scheduling would force `Arc<Mutex<>>`
  around them.

- **The trap/resume model is already multi-scheduler-shaped.** A blocking
  BIF calls `trap_io(fut)` -> `handle.spawn(fut)` onto tokio (off the
  scheduler thread), wraps the `Send + 'static` `JoinHandle`
  (`crates/dreamvm-bif-inet/src/trap.rs:62-104`); the owning scheduler
  polls it with a noop waker at slot boundaries
  (`run_loop/drain.rs:966`). The future never crosses schedulers (a
  `TrapWaiting` process does not migrate). This honours the
  `Handle::block_on`-in-a-BIF ban (stewardship/resilience.md): the
  scheduler thread is never blocked mid-slot.

- **The per-VM isolation arc already made the thread-locals multi-
  scheduler-safe.** `async_bif::CURRENT_PID` is now a per-VM
  `Arc<AsyncBifVmState>` installed into a slot-scoped thread-local at
  slot entry (`crates/dreamvm-resources/src/async_bif.rs:13-23,116`).
  Each scheduler thread installs its own slot's state; no cross-
  contamination. The "CURRENT_PID multi-scheduler safety" backlog item
  is already resolved in code; the runtime adds only a loom test.

- **The cross-scheduler-send transport already exists in pattern.** The
  dist inbox (`SchedulerIo::dist_inbox_tx/rx`, slot-boundary
  `drain_dist_inbox`, `run_loop/mod.rs:207`) and the `DistInboxRouter`
  with `shards: Vec<DistInboxSender>` and a documented pid-routing swap
  point (`crates/dreamvm-resources/src/dist_inbox.rs:548-562`) are the
  exact mechanism cross-scheduler send needs.

## Decision

**DREAM's multi-scheduler runtime is N dedicated OS threads
(`std::thread`), one BEAM scheduler per thread, each owning its run
queue and `ProcessTable` and sharing one `Arc<Environment>`; tokio
remains a separate multi-thread async runtime for trap futures and the
I/O driver, which scheduler threads enter but never run a scheduler loop
on (option (a)).** Specifically:

Decision point 2, the movement clauses in points 3, 5, and 6, and the
corresponding movement consequences below record the deleted first
implementation. Current production has one owner-only queue per scheduler,
fixed resident ownership, queued cross-owner effects, and no steal or handoff
authority. `schedulers_online` reports compatibility topology but does not gate
owner drive or placement under this fixed-residency fallback.

1. **Thread model: option (a).** N = `+S` (default
   `available_parallelism()`). Each scheduler thread runs the existing
   `run_one` slot state machine over its own lock-free per-scheduler
   state, `Handle::enter()`d into the shared tokio runtime. This
   generalises the proven N=1 daemon topology. Options (b) and (c) are
   rejected (synchronous 4000-reduction slots fight tokio's task model;
   reduction-counted preemption must stay the sole fairness authority;
   per-scheduler state must stay lock-free per OTP; stable-thread-per-
   slot thread-locals underpin per-VM isolation). The (c)-hybrid's real
   home is dirty schedulers, a separate later axis gated on a NIF ABI.

2. **Run queues + work-stealing.** Per-scheduler Chase-Lev deque
   (`crossbeam-deque` `Worker`/`Stealer`), one deque per priority level
   (4), mirroring OTP's per-priority `ErtsRunQueue`. Steal-on-idle
   (OTP's `try_steal_task`, `erl_process.c:4640`) is the primary
   balancer; full periodic `check_balance` migration-path computation
   (`erl_process.c:4894`) is a scoped follow-on gated on a fairness
   oracle. Spawn places the child on the spawning scheduler's queue
   (OTP-faithful), imbalance corrected by stealing. crossbeam-deque (not
   a hand-rolled deque) per ADR 0009: the `unsafe` and its concurrency-
   test evidence live in the audited dependency.

3. **Cross-scheduler delivery.** A per-scheduler MPSC inbox
   (generalising the dist-inbox pattern) carries `CrossSchedSignal`
   values to the owning scheduler, drained at slot boundaries. A pid
   resolves to its home scheduler via a home-id encoded at spawn (lock-
   free fast path), with a sharded override consulted only after
   migration. Self-owned targets stay on the existing direct
   `self.table.send` fast path (zero cross-thread cost). The
   `DistInboxRouter` shard-per-scheduler is the *same* routing mechanism.
   Per-sender FIFO is preserved, including across migration, by flushing
   a process's pending cross-scheduler sends before it migrates.

4. **Send + Sync plan.** `Environment` becomes `Sync` through the ownership
   decomposition. `Scheduler` is already `Send`.
   `ProcessTable` and per-process `SignalQueue` stay per-scheduler and
   un-shared (no lock); cross-scheduler effects are an enqueue onto the
   destination scheduler's inbox, applied under that scheduler's `&mut`,
   so the "signal queue MPSC" requirement is satisfied by the
   *inbox* MPSC, not by making the per-process queue concurrent.
   `PortTable` needs `Send` (it moves with its `Scheduler`), not `Sync`
   (no two schedulers share one). Async-BIF caller attribution remains
   scheduler-local and is installed for each slot.

5. **Reduction / preemption.** Per-thread and unchanged: the interpreter
   yields at `fcalls <= 0`; multi-scheduler only changes which thread runs the
   next slot. Process reduction totals, including boundary-operation overshoot,
   remain attached to the process when its owner changes. The JIT participates
   in the same budget through its own execution contract.

6. **Concurrency verification.** Lock-free seams require focused concurrency
   coverage: FIFO and no-loss for the scheduler inbox, work-stealing and
   migration handoff, VM-local async-BIF attribution, and routing that remains
   ordered while a process changes owners. Loom is used where it can model the
   owned primitive; real-thread and real-BEAM tests cover the full runtime.

7. **One-scheduler compatibility.** The one-scheduler mode uses the same
   ownership and delivery model without installing sibling routing on its local
   fast path. Multi-scheduler activation is additionally gated by N>1 behavior,
   shutdown, and throughput coverage.

## Consequences

### Positive

- Multi-core BEAM execution: the lever for the ring / spawn / list-
  compute perf-parity gaps. Scaling toward the 1.5x-of-C-BEAM bar.
- Generalises a *proven* topology (the N=1 daemon thread). Low
  architectural risk; the new surface is concentrated in the cross-
  scheduler seam, testable in isolation with loom before the N>1 flip.
- Per-scheduler state stays lock-free, mirroring OTP's
  `ErtsSchedulerData`: no lock OTP does not have, no shared mutable
  state OTP keeps thread-local.
- The trap/resume model, per-VM isolation, and dist-inbox transport need
  near-zero structural change: they were built decoupled.
- `erlang:system_info(schedulers/schedulers_online)` reports real values,
  fixing the `multi_scheduling -> disabled` parity bug.

### Negative / risks accepted

- **A new concurrency surface.** Cross-scheduler send + work-stealing are
  genuinely concurrent code. Mitigated by loom on every seam and by
  keeping the process tables lock-free (the only concurrency is the MPSC
  inbox and the Chase-Lev deque, both well-understood primitives).
- **A new dependency (`crossbeam-deque`).** Justified: work-stealing
  deques are easy to get subtly wrong; the audited, loom-tested upstream
  is the right call vs forking a Chase-Lev. ADR 0009 satisfied (`unsafe`
  + evidence live in the dep).
- **Balancing is simpler than OTP's full `check_balance`.** DREAM combines
  steal-on-idle with bounded proactive pushes. A slow-producer/fast-consumer
  topology may still balance differently from OTP; the maintained policy and
  fairness coverage live in `docs/design/scheduler/multi-scheduler-runtime.md`.
- **Ports pin their owning process to one scheduler.** A port-heavy process
  cannot be stolen until port ownership has a safe migration protocol.
- **Reduction accounting must survive scheduler changes.** The scheduler now
  records a boundary operation's budget overshoot in the process reduction
  tally, so migration does not discard work already charged.

### Neutral

- Dirty schedulers (the rejected (c)-hybrid's real home) layer on top of
  the present tokio runtime if/when a NIF ABI lands. Not in this ADR's
  scope.
- The Tokio worker pool sizes I/O multiplexing, not BEAM execution, so it need
  not scale 1:1 with `+S` and may be tuned independently.

## Historical amendment: the deleted cross-table migration model

*Added 2026-06-13 and removed from production in August 2026. This section
records the former move-via-inbox implementation. It grants no current movement
authority. The selected future replacement is ADR 0043's consuming,
owner-granted transfer.*

Initial placement distributes process trees across the scheduler set. Dynamic
balancing (an idle scheduler pulling work from a busy one) requires
*migrating* a process across two scheduler tables.
DREAM's `Process` (lifecycle) lives by value in the owning scheduler's
`ProcessTable`, and its `Task` (interp state) lives by value in the
owning scheduler's `Pool`; a run-queue entry is only a pid. So a steal
is not OTP's atomic `p->run_queue` CAS (`erl_process.h:2702`,
`erts_try_change_runq_proc`; OTP's proc is a shared, ref-counted heap
struct, only the scheduling re-homes), but a **physical cross-thread
move of two owned records**.

**Decision: migration is move-via-inbox, not shared-structure.** A
migration is a new `CrossSchedSignal` variant: the thief (idle scheduler)
sends a `MigrateRequest` onto the victim's inbox; the victim, at its
own slot boundary under its own `&mut`, removes the `Process` from its
`ProcessTable` and the `Task` from its `Pool`, packs them into a handoff
envelope, and enqueues it onto the thief's inbox; the thief installs them
under its own `&mut` at its next slot boundary. The records travel by
value over the same MPSC channel used for scheduler signals (`Process`
and `Task` are already `Send`). This **preserves this ADR's central
invariant verbatim**: a process lives in exactly one scheduler's table,
every `&mut Process` runs on its owner, cross-scheduler effects are an
enqueue onto the destination applied under its `&mut` (Decision point 3,
Consequences "process placement and the `&mut self.table` boundary"). The
migration *is* a signal whose payload happens to be a process; it adds no
new concurrency primitive.

The alternative, making `Process`/`Task` live in a shared
`DashMap<Pid, Mutex<Process>>` so migration becomes a cheap re-home tag
(OTP's model), is **rejected** on the same grounds this ADR rejected
option (b) for the runtime: it re-introduces the per-process lock OTP
keeps off the hot path (the interpreter's per-instruction `get_mut`), it
discards the by-value `ProcessTable` ownership used throughout the runtime,
and it re-pays on the common case a cost the inbox already eliminated to "save"
on an event (migration) that is rare by construction. Owned-by-value
tables are *why* the rest of the VM is lock-free; migration pays the
one-time record move so the interpreter never pays a lock.

**Migration requires the residency override directory.** A migrated process no
longer lives where
`pid.id() % N` says, so `home_of` consults a sharded
`pid -> scheduler` override (empty until the first migration, written
only at migration, scrubbed at exit) after the pure resolver. A signal
that races a migration (routed to the old home after the victim packed
the process) is forwarded one hop to the new home rather than dropped:
the migration analogue of OTP's proxy-process forward (`erl_process.c:6460`)
without a standing proxy object. The per-sender FIFO invariant (this
ADR's invariant #2, "including across migration") holds via the
slot-boundary-pack discipline (a process is packed only between slots,
never mid-slot) plus the single-receiver-inbox FIFO. The steal *policy*
(steal half the victim's
lower-priority lane, capped; anti-thrash guards) follows OTP's
`try_steal_task_from_victim` (`erl_process.c:4468`); the full periodic
`check_balance` push (`erl_process.c:4894`) remains unnecessary unless a
maintained fairness workload demonstrates a gap. See
`docs/design/scheduler/scheduler-migration.md`.

## References

- `docs/design/scheduler/scheduler-migration.md`: current fixed residency, the
  deleted move-via-inbox history, and the selected future owner-granted
  transfer.
- `docs/design/scheduler/multi-scheduler-runtime.md`: the full architecture +
  roadmap (this ADR is the core commitment), including the `Arc<Environment>`
  ownership split and synchronization choices.
- OTP source: `OTP/erts/emulator/beam/erl_process.{c,h}`
  (`ErtsSchedulerData` per-scheduler state `erl_process.h:687`;
  `try_steal_task` `erl_process.c:4640`; `check_balance`
  `erl_process.c:4894`; `erts_migration_paths` `erl_process.c:4785`;
  `scheduler_wait` `erl_process.c:3452`; balance cadence
  `ERTS_RUNQ_CHECK_BALANCE_REDS_PER_SCHED` `erl_process.c:63`),
  `erl_vm.h:53` (`CONTEXT_REDS 4000`).
- DREAM source: `dreamvm-cli::daemon_cmd::serve::drive_scheduler_until_signal` and
  `dreamvm-host-runtime::SchedulerRuntime` (scheduler thread ownership),
  `dreamvm-sched::SchedulerSet` (construction and routing), the scheduler run
  loop (slot execution and trap resume), and
  `dreamvm-resources::async_bif` (scheduler-local current-process attribution).
- ADR 0008 (differential testing), ADR 0009 (feature-gated `unsafe`).

Source paths beginning with `OTP/` are relative to the upstream OTP tree.
