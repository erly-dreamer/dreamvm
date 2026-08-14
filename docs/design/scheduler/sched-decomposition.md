# Scheduler crate layout

`dreamvm-sched` is split by ownership boundary rather than by the order in
which the code was implemented. This page is a short map for maintainers who
need to find scheduler code. The full behavioral contract lives in the
[`dreamvm-sched` scope](../../crates/dreamvm-sched.md); the thread and migration
model lives in [Multi-scheduler runtime](multi-scheduler-runtime.md).

## Runtime shapes

The crate supports two related runtimes:

- `ProcessKernel` is the native-process runtime. It owns local processes,
  mailboxes, links, monitors, timers, native hosts, fibers, and host ingress.
- With the `beam` feature, `Scheduler` contains that kernel and adds BEAM
  execution, code services, ports, distribution, and OTP boot services.

The BEAM scheduler is composed from three ownership layers:

```text
Arc<Environment>                 shared by every scheduler in one VM
        |
Scheduler                       owned by one scheduler thread
  |- ProcessKernel              process lifecycle and native hosts
  |- Pool<LatencyPolicy>        BEAM tasks and run queues
  |- SchedulerIo                scheduler-local ports and inbox receivers
  `- ControllerSet              OTP boot and application services
        |
Process + Task                  one lifecycle record and one execution record
```

`Environment` is shared. The process table, run queue, receiving channel
halves, port table, and slot caches are scheduler-local. Static non-base
placement is VM-shared coordination state, while each resident and its queue
token remain owned by one fixed scheduler. Code outside the owner thread
communicates with a scheduler through typed inboxes rather than borrowing its
process table.

## Where code lives

| Area | Main files | Responsibility |
| --- | --- | --- |
| Public feature split | `lib.rs` | Selects native-only or BEAM-backed runtime exports. |
| Native process runtime | `process_kernel.rs`, `spawn_child.rs`, `fiber.rs` | Process lifecycle, host effects, timers, native process homes, and fiber polling. |
| BEAM scheduler shell | `beam.rs` | Construction, public scheduler accessors, and composition of the subsystems below. |
| Shared VM state | `environment.rs`, `module_registry.rs`, `autoload.rs` | Atoms, BIF tables, code, ETS, registries, configuration, and code-load coordination. |
| Slot execution | `run_loop/` | Boundary drains, interpreter dispatch, result handling, exit policy, and module-load completion. |
| Runnable work | `pool.rs`, `queue.rs`, `task.rs` | Priority queues, queue membership, and interpreter task state. |
| Scheduler-local I/O | `io.rs` | Port ownership and the receiving sides of distribution and runtime channels. |
| OTP services | `controllers/` | Boot executor, application controller, and embedded runtime fixtures. |
| Sibling coordination | `scheduler_set.rs`, `routing.rs`, `affinity.rs` | Scheduler construction, fixed-residency routing, static placement, and affinity policy. |
| Diagnostics | `break_info.rs`, `drive_ledger.rs` | Break-menu snapshots and scheduler-drive diagnostics. |

The files are intentionally not one type per file. A helper stays near the
state machine whose invariant it serves; a new abstraction should be extracted
only when it has a distinct owner or contract.

## Slot-boundary rule

`Scheduler::run_one` is the single place that folds outside work into
scheduler-owned state. A normal slot:

- observes halt and timer state;
- drains completed traps, distribution, sockets, ports, host effects, child
  starts, queries, and cross-scheduler signals;
- selects one runnable process and runs a bounded reduction slot;
- applies the result, accounts reductions, performs boundary GC, and handles
  lifecycle cleanup; and
- publishes any wakeups or migrations produced by that work.

Keep I/O, parsing, long native work, and waits away from this thread. Their
completion returns through a typed inbox and is applied at a later boundary.
The scheduler may take short snapshots from shared state, but it must not keep
an environment lock while interpreting a process or calling user code.

## Change checklist

When adding scheduler state, decide its owner before choosing its type:

- VM-wide immutable or internally synchronized state belongs in
  `Environment`.
- State touched only by one scheduler thread belongs on `Scheduler`,
  `ProcessKernel`, `SchedulerIo`, or `Pool`.
- Process lifecycle state belongs on the single `Process` record; interpreter
  execution state belongs on its `Task`.
- Off-thread producers need a typed request and a wake edge, not a shared
  mutable process table.
- Process removal must use the scheduler termination seam so links, monitors,
  ports, resources, native routes, ETS ownership, and tracing are cleaned up in
  one place.

Run `cargo xtask check-layers` after changing dependencies. Concurrency changes
also need focused real-thread coverage, and state-machine races should use loom
where a small model can express the invariant.
