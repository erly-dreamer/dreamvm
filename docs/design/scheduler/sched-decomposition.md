# Scheduler crate layout

Status: Current. Selected extensions follow the
[runtime delivery plan](../../plans/runtime-architecture-ceiling-removal.md).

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
  |- ProcessKernel              process state and resident authority
  |    |- ProcessState          resident-independent process services
  |    `- ResidentStore         resident bodies, BEAM tasks, and run lanes
  |- SchedulerIo                scheduler-local ports and inbox receivers
  `- ControllerSet              OTP boot and application services
        |
ResidentBody                    one process and one execution association
```

`Environment` is shared. `ProcessKernel` owns one `ProcessState` and one
`ResidentStore`. The Store owns each boxed process body, its optional BEAM
`Task`, and its sole lane membership. Receiving channel halves, the port table,
and slot caches remain scheduler-local. Static non-base placement is VM-shared
coordination state, while each resident remains owned by one fixed scheduler.
Code outside the owner thread communicates through typed inboxes rather than
borrowing resident storage.

## Where code lives

| Area | Main files | Responsibility |
| --- | --- | --- |
| Public feature split | `lib.rs` | Selects native-only or BEAM-backed runtime exports. |
| Native process runtime | `process_kernel.rs` and `process_kernel/`, `spawn_child.rs`, `fiber.rs` | Process lifecycle, host effects, timers, native process homes, and fiber polling. |
| BEAM scheduler shell | `beam.rs` | Construction, public scheduler accessors, and composition of the subsystems below. |
| Shared VM state | `environment.rs`, `module_registry.rs`, `autoload.rs` | Atoms, BIF tables, code, ETS, registries, configuration, and code-load coordination. |
| Slot execution | `run_loop/` | Boundary drains, interpreter dispatch, result handling, exit policy, and module-load completion. |
| Resident and runnable work | `resident_store.rs`, `task.rs` | Stable resident slots, intrusive priority lanes, exact leases, and interpreter task state. |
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
- consumes the lease into one close, park, or queue disposition and publishes
  resulting wakeups.

Keep I/O, parsing, long native work, and waits away from this thread. Their
completion returns through a typed inbox and is applied at a later boundary.
The scheduler may take short snapshots from shared state, but it must not keep
an environment lock while interpreting a process or calling user code.

## Change checklist

When adding scheduler state, decide its owner before choosing its type:

- VM-wide immutable or internally synchronized state belongs in
  `Environment`.
- State touched only by one scheduler thread belongs on `Scheduler`,
  `ProcessKernel`, `ResidentStore`, or `SchedulerIo`.
- Process lifecycle and execution state belong in one `ResidentBody` cohort.
  A BEAM resident's interpreter state remains in its Store-owned `Task`.
- Off-thread producers need a typed request and a wake edge, not a shared
  mutable resident store.
- Process removal must use the scheduler termination seam so links, monitors,
  ports, resources, native routes, ETS ownership, and tracing are cleaned up in
  one place.

Run `cargo xtask check-layers` after changing dependencies. Concurrency changes
also need focused real-thread coverage, and state-machine races should use loom
where a small model can express the invariant.
