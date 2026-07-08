# Scheduler task and process slot join

## Triage note (2026-07-02 pull)

Pulled 2026-07-02 from `origin/zeek/perf-ideas` (reviewed, PULL tier; full
record: `docs/perf/runs/zeek-triage-2026-07-02.md`). Targets the NUMBER of
same-pid lookups in the `run_one` slot boundary (~5 across `Pool.tasks` +
`ProcessTable`), the ~11% prologue residual that the shipped local-pid keying
made cheap-per-lookup but did not reduce in count. SEQUENCING: the cheap leg
("~5x table.get -> one get_mut") is already in the in-flight papercut bundle;
this doc is the principled follow-on. Scope it as "after the papercut lands,
does a RunningSlot snapshot remove the residual?" Fold in the per-slot
thread-local current-context installs + the `RwLock<Option<Pid>>` current-pid
write (zeek's slot-current-context.md) as the same-boundary companion. The
hard part is the borrow shape around the dispatcher, not the idea. Gate on
differential status/priority/trace/save-calls/exit parity.

## Status

Research candidate. This focuses on the hot scheduler slot boundary where the
same pid repeatedly crosses the `Pool` task map and the `ProcessTable` lifecycle
map.

Partial landed 2026-07-08: the dequeue path no longer performs a duplicate task
lookup, and the slot entry `ProcessTable` borrow now covers the Running
transition, signal-cap check, and trace/save-calls cache sync. The larger
`RunningSlot` shape, especially post-dispatch lifecycle and GC-borrow
consolidation, remains open. See
`docs/perf/runs/scheduler-slot-context-cache-2026-07-08.md`.

Additional partial landed 2026-07-08: the drive-until-done loops can continue a
single yielded process directly when no other runnable work or boundary event is
pending. Public `run_one()` remains a one-slot inspection API. This cuts the
empty slot-prologue cost for single-runnable recursive JIT rows while leaving
the broader `RunningSlot` join open. See
`docs/perf/runs/scheduler-same-process-continuation-2026-07-08.md`.

Additional partial landed 2026-07-08: `ProcessBifCtx` now carries
`RunningSlotContext`, sampled while the scheduler already owns the process table
entry. The dispatcher uses it for parked introspection and parked purge scan
entry decisions, the GC prepass collapses repeated same-pid task/table probes,
and same-process continuation bursts retain the async-BIF pid attribution slot
until the burst guard drops. This removed the visible
`async_bif::clear_current_slot` and purge no-work rows from the focused `fib`
profile. See `docs/perf/runs/scheduler-running-slot-state-2026-07-08.md`.

Additional partial landed 2026-07-08: same-process continuation bursts now
retain `Running` status and reuse the slot-entry trace/save-calls caches when
the process table still matches the task cache and no rare entry work is
parked. Scheduler trace hooks are also guarded by the slot-local trace cache,
and default-disabled diagnostic probes are skipped inside an admitted
continuation burst. This removes more same-pid slot-boundary work but leaves
the broader post-dispatch lifecycle and GC-borrow join open. See
`docs/perf/runs/scheduler-continuation-cache-gates-2026-07-08.md`.

Additional partial landed 2026-07-08: the post-dispatch epilogue now snapshots
`fcalls`, trace flags, IP, and rare diagnostic MFA module from the already
dequeued task instead of re-probing the pool for those facts. The reduction-yield
arm also combines resume-IP update, scheduler-side priority sync, and
same-process entry-cache proof into one pool touch. This removes another
slice of same-pid slot-boundary work while leaving the full post-dispatch
lifecycle and GC-borrow join open. See
`docs/perf/runs/scheduler-post-dispatch-slot-join-2026-07-08.md`.

## Current shape

The split is clean and correctness-friendly:

- `Pool` owns runnable queues, an `in_queue` set, and `tasks:
  HashMap<ErlPid, Task<P>>` (`crates/dreamvm-sched/src/pool.rs:33`).
- `Task` owns execution state, module Arc, priority, migration cooldown, and
  profiling flags (`crates/dreamvm-sched/src/task.rs:39`).
- `ProcessTable` owns lifecycle state in `processes: HashMap<ErlPid, Process>`
  (`crates/dreamvm-process/src/table.rs:1008`).
- `run_one` dequeues a pid, checks the task map, then re-borrows the task
  (`crates/dreamvm-sched/src/run_loop/mod.rs:531`,
  `crates/dreamvm-sched/src/run_loop/mod.rs:570`).
- The same slot then looks into `ProcessTable` for status, signal queue length,
  trace flags, and save-calls depth
  (`crates/dreamvm-sched/src/run_loop/mod.rs:590`,
  `crates/dreamvm-sched/src/run_loop/mod.rs:630`,
  `crates/dreamvm-sched/src/run_loop/mod.rs:683`).

The clean split also means a short slot pays several full-pid hash lookups
against two independent maps. That cost is currently hidden by interpreter
dispatch, but it can become visible after JIT work or in short-slot workloads.

## Candidate experiments

### Slot-boundary lookup attribution

Add disabled-default counters for:

- `Pool::get_task`, `get_task_mut`, `has_task`, and queue membership lookups per
  scheduled slot
- `ProcessTable::get`, `get_mut`, `is_alive`, and status writes per slot
- repeated lookups for the same pid inside one `run_one`
- table lookups avoided by wakeup and host-op batching
- pid hash bytes or key class, especially local pid versus full pid

Expected upside: high for attribution.

Risk: low if counters stay out of the default path.

### Running slot handle

Introduce an internal `RunningSlot` or `RunningProcessSlot` helper that is built
once after dequeue and carries the pid plus the small amount of process hot
state needed at slot entry:

- process status
- trace flags and save-calls depth
- signal queue length, when the cap is enabled
- priority mirror or priority sync state
- task mutable access

The helper does not need to hold a long-lived borrow across the whole
dispatcher. It can instead make the lookup sites explicit and collapse repeated
same-pid reads into one pre-slot snapshot plus one post-slot writeback.

Expected upside: low to medium per slot, higher once dispatch cost falls.

Risk: medium. The borrow shape around dispatcher calls and BIF table access is
the hard part.

### Local pid keys for scheduler-owned maps

Move `Pool` and per-scheduler `ProcessTable` maps toward a compact local key:

- keep full `ErlPid` at API boundaries and for remote maps
- key scheduler-local maps by `(id, serial)` or another packed local process id
- derive the home scheduler and local key once at boundaries
- retain exact creation and stale pid checks at ingress

This is the branch-sized form of the local identity idea in
`investigate-later.md`.

Expected upside: medium for every slot and wakeup. It also helps registry and
host routing experiments.

Risk: medium to high. Identity bugs are subtle and cross-node tests must stay
strong.

### Hot lifecycle mirrors

Some fields are already mirrored into `Task` or `ProcessImpl`, such as priority
and trace flags. Make this explicit:

- identify fields read every slot but mutated rarely
- assign one authoritative owner for each field
- copy to the execution side at slot entry only when an epoch changed
- write back only when the dispatcher actually changed the field

Expected upside: low to medium.

Risk: medium. Mirrored state can drift if mutation paths are missed.

### Scheduler-local process arena

Longer arc: represent scheduler-owned processes and tasks in a dense arena keyed
by local pid id, with hot task and lifecycle fields close together. Preserve the
crate boundary through handle traits or narrow adapter methods rather than
making `dreamvm-process` depend on scheduler internals.

Expected upside: medium to high for cache locality and hash elimination.

Risk: high. This is a structural refactor and should follow smaller attribution.

## Fastest maintainable track

Start with:

- counters
- local pid key microbench
- a `RunningSlot` helper that reduces repeated reads without changing storage
- explicit hot-field mirror documentation
- only then move maps to local keys

## Fastest-period track

If attribution says slot lookup overhead is material:

- dense local-key storage for task and process maps
- direct index access for local pids
- feature-gated fastest map/hash alternatives
- possibly unsafe indexed access only with ADR-0009 evidence and strong stale
  pid guards

The safe path should be the default. Unsafe is not justified until local-keyed
safe storage has been measured.

## Attribution plan

Bench:

- short-slot ping-pong
- ring and process-churn microbenches
- spawn burst followed by immediate receive
- wakeup-heavy monitor or alias workloads
- same benchmarks after JIT work, where scheduler overhead is less hidden

Success criteria:

- map lookup counts per slot fall
- throughput improves on short-slot workloads
- no semantic drift in status, priority, trace, save-calls, or exit handling
- the local-key representation proves itself before larger arena work starts

## Notes

This is adjacent to [[experiments/slot-current-context]] and
[[experiments/wakeup-queue-batching]], but it targets the central
task/lifecycle split rather than thread-local publication or wakeup vector
handling.
