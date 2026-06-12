# 0014: Multi-scheduler runtime -- N dedicated scheduler threads over a shared `Arc<Environment>`

Status: Accepted -- IMPLEMENTED (R1-R6 landed; the multi-scheduler runtime is
COMPLETE, with two scoped follow-ons noted in `multi-scheduler-runtime.md`
"After R6": cross-table migration / steal-on-idle work-pulling, and the
`DistInboxRouter` N-shard cross-node fan-out)
Date: 2026-06-12

## Context

DREAM is single-scheduler. A single scheduler loses any multi-core
comparison against C BEAM, and the measured v0.6 perf gaps -- ring
throughput ~98x, spawn cost, list-compute (sieve) -- have a multi-core
runtime as a primary lever (`MEMORY.md` "v0.6 parallel sweep COMPLETE +
perf bar adjudicated"; backlog "## Substrate / scheduler readiness",
which names "Multi-scheduler / threaded pool execution" the **headline
v0.6 substrate item**). C BEAM has had SMP schedulers since R12 (2007);
parity requires DREAM to run N BEAM schedulers across N cores.

The `Scheduler` / `Environment` / `ControllerSet` structural split is
done, and `docs/design/scheduler-environment-decomposition.md` (8 chunks)
makes `Environment` shareable as `Arc<Environment>` without changing
scheduler cardinality. That decomposition explicitly defers the N-thread
*runtime* -- cross-scheduler send (its H4), port migration (H6), shared
halt (H7), work-stealing, `fcalls` carry-forward -- to "a separate,
dependent chunk series." This ADR decides that runtime; the full
architecture + roadmap is `docs/design/multi-scheduler-runtime.md`.

The decision space (from the maintainer mandate): (a) N dedicated OS
threads each running a scheduler loop, tokio as a separate async runtime
for trap futures; (b) tokio worker threads double as schedulers (each
BEAM process / scheduler loop is a tokio task); (c) a hybrid.

### The decisive facts (verified against source)

- **DREAM already runs option (a) at N=1 in production.** The daemon
  drives `scheduler.run_one()` on a dedicated `std::thread::spawn`
  thread named `dreamvm-scheduler` (16 MiB stack,
  `dreamvm_sched::BEAM_INTERP_STACK_SIZE`), `Handle::enter()`d into a
  multi-thread tokio runtime, while tokio's workers run the mio I/O
  driver and spawned trap tasks
  (`crates/dreamvm-cli/src/daemon_cmd.rs::drive_scheduler_until_signal`,
  the "Why the std::thread split (and not `block_in_place`)" comment:
  with the scheduler on the `block_on` thread, mio readiness never fired
  within the test budget; the dedicated-thread split works). `Scheduler`
  is therefore already `Send` -- it crosses the thread boundary by value
  today.

- **The interpreter dispatch loop is synchronous and long-running.**
  `Dispatcher::run()` executes up to `LatencyPolicy::SLOT_BUDGET = 4000`
  reductions (`crates/dreamvm-interp/src/lib.rs:587`) per slot with no
  internal `.await`. C BEAM's `CONTEXT_REDS` is also `4000`
  (`~/github/erlang/otp/erts/emulator/beam/erl_vm.h:53`). Running a
  4000-reduction synchronous burst as a tokio task is the "blocking the
  executor" anti-pattern; it would need `block_in_place`/`spawn_blocking`
  per slot -- option (a) with extra indirection.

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

4. **Send + Sync plan.** `Environment` becomes `Sync` via the
   decomposition (chunks 1-8). `Scheduler` is already `Send`.
   `ProcessTable` and per-process `SignalQueue` stay per-scheduler and
   un-shared (no lock); cross-scheduler effects are an enqueue onto the
   destination scheduler's inbox, applied under that scheduler's `&mut`
   -- so the "signal queue MPSC" requirement is satisfied by the
   *inbox* MPSC, not by making the per-process queue concurrent.
   `PortTable` needs `Send` (it moves with its `Scheduler`), not `Sync`
   (no two schedulers share one). `async_bif::CURRENT_PID` is already
   correct (verification + loom test only).

5. **Reduction / preemption.** Per-thread and unchanged: the interpreter
   yields at `fcalls <= 0`; multi-scheduler only changes which thread
   runs the next slot. `fcalls` carry-forward (OTP's watermark vs
   DREAM's per-slot reset) is fixed as an independent chunk -- it is a
   fairness divergence present at N=1 too, orthogonal to thread count.
   The JIT-Tier-1 preemption gap stays a JIT concern; the interpreter
   carries the v0.6 headline workloads, so multi-scheduler does not
   block on it.

6. **loom DoD.** Every chunk touching a lock-free seam ships a
   `#[cfg(loom)]` harness in the same commit: cross-scheduler MPSC inbox
   (FIFO + no-loss), work-stealing deque integration, `DistInboxRouter`
   sharding, `PortTable` notify race, `AsyncBifVmState` isolation,
   migration-FIFO flush.

7. **Incremental landing.** Six runtime chunks R1-R6 after decomposition
   chunk 8. R1-R5 keep N=1 byte-identical (real-`.beam`-fixture suite is
   the gate at each step); R6 is the N>1 flip, gated additionally by a
   multi-core throughput measurement toward the 1.5x-of-C-BEAM bar and
   the full acceptance / dist / Phoenix suites under N>1.

## Consequences

### Positive

- Multi-core BEAM execution: the lever for the ring / spawn / list-
  compute perf-parity gaps. Scaling toward the 1.5x-of-C-BEAM bar.
- Generalises a *proven* topology (the N=1 daemon thread). Low
  architectural risk; the new surface is concentrated in the cross-
  scheduler seam, testable in isolation with loom before the N>1 flip.
- Per-scheduler state stays lock-free, mirroring OTP's
  `ErtsSchedulerData` -- no lock OTP does not have, no shared mutable
  state OTP keeps thread-local.
- The trap/resume model, per-VM isolation, and dist-inbox transport need
  near-zero structural change -- they were built decoupled.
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
- **Steal-on-idle is not OTP's full `check_balance`.** A
  slow-producer/fast-consumer topology could be less fair than OTP until
  the periodic-rebalance follow-on lands. Accepted: steal-on-idle covers
  the named workloads; the gap has a trigger (a fairness oracle), not a
  silent defer.
- **Ports pinned to their owner's scheduler** (no migration at v0.6,
  decomposition H6). A port-heavy process cannot be stolen. Accepted
  with a trigger.
- **fcalls carry-forward is a behaviour change** (vs the current per-slot
  reset). It moves DREAM *toward* OTP, gated by the K3 reduction-cost
  fixtures and a fairness micro-fixture.

### Neutral

- Dirty schedulers (the rejected (c)-hybrid's real home) layer on top of
  the present tokio runtime if/when a NIF ABI lands. Not in this ADR's
  scope.
- The tokio worker pool sizes I/O multiplexing, not BEAM execution, so
  it need not scale 1:1 with `+S`. The daemon's current
  `worker_threads = CPU count` is likely oversized once BEAM execution
  moves off the tokio pool; tuned at R6.

## References

- `docs/design/multi-scheduler-runtime.md` -- the full architecture +
  roadmap (this ADR is the core commitment).
- `docs/design/scheduler-environment-decomposition.md` -- the
  prerequisite `Arc<Environment>` chunk series (1-8).
- OTP source: `~/github/erlang/otp/erts/emulator/beam/erl_process.{c,h}`
  (`ErtsSchedulerData` per-scheduler state `erl_process.h:687`;
  `try_steal_task` `erl_process.c:4640`; `check_balance`
  `erl_process.c:4894`; `erts_migration_paths` `erl_process.c:4785`;
  `scheduler_wait` `erl_process.c:3452`; balance cadence
  `ERTS_RUNQ_CHECK_BALANCE_REDS_PER_SCHED` `erl_process.c:63`),
  `erl_vm.h:53` (`CONTEXT_REDS 4000`).
- DREAM source: `daemon_cmd.rs::drive_scheduler_until_signal` (the N=1
  dedicated-thread topology), `dreamvm-interp/src/lib.rs:587,716`
  (SLOT_BUDGET + should_yield), `run_loop/mod.rs:159` (the slot state
  machine), `run_loop/drain.rs:966` (trap resume),
  `dreamvm-bif-inet/src/trap.rs:62` (trap_io spawn),
  `dreamvm-resources/src/async_bif.rs` (per-VM CURRENT_PID),
  `dreamvm-resources/src/dist_inbox.rs:550` (DistInboxRouter sharding).
- ADR 0008 (differential testing), ADR 0009 (feature-gated `unsafe`).
