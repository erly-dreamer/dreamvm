# Concurrency: scheduler run loops and trap-and-resume

Status: Current. Selected extensions follow the
[runtime delivery plan](../../plans/runtime-architecture-ceiling-removal.md).

DREAM runs BEAM work on dedicated scheduler threads. Each scheduler's
`ProcessKernel` owns one `ProcessState` and one `ResidentStore`, while every
scheduler in a VM shares the VM environment. The Store owns resident bodies,
BEAM tasks, and run lanes. Tokio runs asynchronous I/O and other work that must
not block a scheduler.

This page explains how one scheduler slice runs, how an asynchronous BIF parks
and resumes its caller, and how the command-line and embedded runtimes drive a
set of schedulers. [Multi-scheduler runtime](multi-scheduler-runtime.md) covers
placement, cross-scheduler delivery, migration, and ownership in more detail.

## Why I/O must leave the scheduler thread

A scheduler may have many runnable or parked BEAM processes. Calling
`Handle::block_on` inside a BIF would stop every process owned by that scheduler
until the I/O completed. A process waiting indefinitely in `gen_tcp:accept/1`,
for example, would prevent connection handlers, timers, and distribution work
on the same scheduler from making progress.

Blocking I/O BIFs therefore return an asynchronous continuation. The caller
parks, Tokio drives the I/O, and the owning scheduler resumes the process when
the result is ready. Other schedulers and Tokio workers continue independently.

## Trap-and-resume

The generic native and fiber trap path has four parts:

1. A BIF that needs asynchronous work returns `NativeOutcome::Trap(future)`.
   The future owns its operation and result; there is no process-global trap
   registry or result channel.
2. The interpreter turns that outcome into `InterpError::Trapped`, carrying the
   future and the instruction after the BIF call.
3. The scheduler stores the future on the process, advances its instruction
   pointer, and parks it as `ProcessStatus::TrapWaiting`.
4. At scheduler boundaries, `resume_completed_traps` polls the owning
   scheduler's published trap futures. A completed value goes into `X[0]`; an
   error becomes the process's pending exception. The process is then runnable
   at the saved instruction.

Selected direct ProcessBIF calls use a stricter variation. Before the future
becomes visible, the interpreter arms one move-only parked continuation paired
with that future. It retains the exact ProcessBIF call, its issuing executable
generation, the prepared X0 destination, and either the ordinary continuation
IP or the tail-call shape. Installing the pair does not advance the ordinary
IP or arm tail return. Ready settlement publishes the result to the saved
destination or installs the exception, then records its matching terminal
latch. It then consumes the holder and either advances to the saved ordinary
IP or arms the canonical tail-return step. Generic native and fiber traps
continue to use the X0 and saved-instruction behavior above.

`TrapWaiting` is distinct from a process waiting in `receive`. An unrelated
message should wake a receive waiter so it can inspect its mailbox, but it must
not make an ordinary I/O trap return early with an unfinished value. The
message remains available for the process after the trap completes. Mailbox-
aware native operations use an explicit await state rather than relying on an
ordinary trap wake.

Trap futures stay with their process and remain on their admission owner while
active.
Fibers use the same pending-future storage but are also pinned to the scheduler
thread that first polls their stack.

This is DREAM's analogue of OTP's BIF trap convention: a BIF that cannot finish
inside one scheduler slice preserves a continuation and yields until its
dependency is ready.

## VM and resource attribution

Before dispatching a slot, a scheduler installs the VM-scoped registries and
the current process identity for that thread. Socket, TLS, port, and resource
paths can then attribute newly created state to the correct VM and process.
The slot state is cleared after dispatch.

Each scheduler has its own attribution state. Several VMs may run in one OS
process without sharing current-pid state, and several schedulers in one VM may
run concurrently without overwriting one another. Off-slot test helpers use a
thread-local fallback; that fallback is not an embedding boundary.

## Driving a scheduler set

The command-line runtime builds a `SchedulerSet` from `+S N:M`. It starts one
dedicated OS thread for each scheduler, with `N` total workers and `M` initially
online. The primary scheduler coordinates boot, shutdown, and the command-line
distribution service. Siblings run the same slot state machine and receive
cross-scheduler wakes through their inboxes.

Every physical worker repeatedly:

- applies pending cross-scheduler, host, socket, port, timer, and async
  completions;
- dequeues one exact `RunLease` and dispatches one bounded process slice;
- accounts for the reductions and state transitions from that slice; and
- looks for local work before parking on its notification sources and nearest
  deadline.

Every lease owns one withdrawn resident body for the slice and is consumed into
one close, park, or queue disposition. Production does not use the deleted raw
`ProcessTable`, task-pool, or priority-queue authorities. Inline same-process
continuation is conservatively disabled until the Store can select that exact
expected resident without recreating a second runnable-work authority.

`schedulers_online` remains observable configuration state under the pinned
fallback. A worker above that count still runs its complete local event loop;
suppressing it would strand resident timers and external ingress. Full online
enforcement requires owner-granted transfer of complete residents and their
scheduler-local sources.

The embedded BEAM runtime uses the same `SchedulerSet` ownership through
`VmConfig::scheduler_topology`. It joins every worker on startup rollback,
graceful shutdown, and `Drop`, whether DREAM owns the Tokio runtime or borrows a
host handle. Named embedded distribution uses the same topology: its primary
worker owns the peer pool while sibling runtime services publish
outbound work and receive fixed-owner completions. Node lifecycle events
fan out to scheduler-local observers, and the distribution foundation service
outlives application services during shutdown.

The Rust-only `native-processes` runtime does not expose `SchedulerTopology`.
Its process homes have their own execution contracts, and the native
`ProcessKernel` does not yet have a sibling-sharding design.

## Reduction accounting

Reduction-counted preemption is independent of scheduler count:

- Each interpreted instruction charges its cost to the current slot budget.
  When the budget is exhausted, the interpreter yields and the scheduler puts
  the resident back on the appropriate Store lane through its lease
  disposition.
- A BIF charges its declared cost before its result is handled, so successful,
  raising, and trapping calls account for the work already performed.
- Operations with data-dependent work add explicit charges. ETS scans, for
  example, charge in proportion to the records inspected.
- Waiting for an asynchronous dependency does not consume reductions. Only the
  trap setup and the work performed when the continuation runs are charged.

The JIT participates in the same budget and returns its remaining count to the
scheduler on completion or yield. The exact interpreter and JIT contracts live
in [Reduction cost model](reduction-cost-model.md) and the
[`dreamvm-jit-cranelift` scope](../../crates/dreamvm-jit-cranelift.md).

## Verification

The runtime uses real `.beam` fixtures for behavior visible to BEAM code. The
main coverage includes:

- `dreamvm-sched/tests/async_bif_trap.rs` for accept, receive, and many parked
  I/O callers without scheduler starvation;
- `dreamvm-sched/tests/pending_trap_resume.rs` and
  `kill_trap_parked_no_continuation.rs` for completion and exit behavior;
- `dreamvm-sched/tests/schedulers_online_park.rs` for reporting-only online
  topology and complete fixed-owner progress;
- the pinned-residency, cross-scheduler host-operation, and multi-scheduler
  stress tests for ownership and wake routing; and
- `dreamvm-host-runtime/tests/embed_gateway.rs` for embedded topology, reported
  online counts, owned and borrowed Tokio runtimes, rollback, shutdown, and
  `Drop`.

When changing a BIF or scheduler path, test both the one-scheduler fast path and
an N>1 path that places the producer and receiver on different schedulers.
