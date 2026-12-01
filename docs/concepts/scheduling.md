# Scheduling and fairness

The BEAM runs millions of processes on a handful of OS threads and still
answers a request that arrived a moment ago. That is a consequence of the VM
being able to take a thread back.

## Preemption without cooperation

Most concurrency runtimes are cooperative: a task runs until it yields, and a
task that never yields owns its thread until it finishes. Under load, one
expensive operation delays everything sharing that thread.

The BEAM charges each process *reductions* for the work it performs and
suspends it when the budget runs out. Nothing in the process asked to yield;
the VM took the thread back. Latency therefore stays bounded by the budget
rather than by the worst-behaved piece of code in the system.

BEAM code can read the per-process budget with
`erlang:system_info(context_reductions)`. DREAM reports 4,000, matching the
pinned OTP release and the budget used by its production scheduler. Libraries
use this value to size work to one scheduler slot; it is a read-only runtime
contract rather than a tuning option.

Isolation stops a failure from spreading, and preemption stops a *slow* process
from starving its neighbours. For exact `erlang:suspend_process/1` and
`receive ... after` parked-receive deadline details, see the
[BEAM compatibility matrix](../reference/beam-compat-matrix.md),
[OTP implementation differences](../reference/otp-implementation-differences.md),
and [OTP parity gaps](../reference/otp-parity-gaps.md).

## Native code and adaptive fairness

Reduction accounting works because the VM executes BEAM bytecode and native JIT
code at checked loop and call boundaries. Natively compiled Rust BIFs are
opaque until they return, so DREAM monitors them at the boundary:

- A `#[bif]` charges 1 reduction by default and calibrates live scheduler
  reduction costs automatically from observed thread CPU time and input size.
- A BIF whose internal work scales beyond its input can charge explicitly with
  `ctx.charge_bytes`, `ctx.charge_items`, or `ctx.charge_work`.
- A turn that runs past `2 ms` is recorded as a slice-overrun event, without
  billing extra reductions; native calls routinely exceeding `1 ms` emit a
  fairness warning. Fairness comes from calibration: a call that measures slow
  bills a correspondingly larger cost, up to a whole slice, so its process
  yields sooner.
- Work that blocks or exceeds sub-millisecond latency belongs on a dirty
  scheduler, an async process, or a dedicated thread process.
- For deterministic simulation (`dreamvm test --sim`), DREAM uses cooperative
  virtual-clock scheduling (`SimCluster` and fixed reduction rules) without
  reading host wall clocks, and shrinks multi-node failure schedules via delta
  debugging. Separate in-process `VmIsolate` instances enforce hard reduction
  caps through fuel budgets.

## Three homes because Rust suspends three ways

The BEAM has one execution model, so an Erlang process needs no choice about
where it runs. Rust arrives with three ways to wait, and DREAM gives each a
matching process home while keeping one uniform `Pid` and mailbox model:

| Process home | How it waits | Scheduler placement | Best fit |
| --- | --- | --- | --- |
| **Async** (`ProcessSpec::async_task`) | `.await` futures | Polled on a DREAM scheduler; Tokio's context (owned or borrowed runtime) supplies timers and I/O | Network I/O, HTTP, database clients, timers |
| **Thread** (`ProcessSpec::thread`) | Blocking syscalls or FFI | Admission-bounded OS thread pool (`thread_ceiling`) | Blocking C libraries, synchronous disk or CPU work |
| **Fiber** (`ProcessSpec::fiber`, `fiber` feature) | Sequential mailbox `recv` | VM scheduler coroutine stack (4,000-reduction slices) | Sequential protocols and direct BEAM calls |

```rust,ignore
// All three homes expose the same ProcessHandle, Pid, links, and monitors:
let io_worker = node.spawn_process(ProcessSpec::async_task(run_http_client)).await?;
let pdf_worker = node.spawn_process(ProcessSpec::thread(run_blocking_pdf)).await?;
let seq_worker = node.spawn_process(ProcessSpec::fiber(run_state_machine)).await?;
```

An async process yields only where an `.await` actually waits: blocking inside
a poll step stalls the DREAM scheduler thread, and an `.await` on a future that
is already ready continues without yielding. A fiber gives you a sequential
*style*, not permission to block; a thread
process makes blocking safe by giving it a private OS thread bounded by
`thread_ceiling`. Dirty schedulers serve the same purpose for BIFs: a separate
pool where work that would monopolize a normal scheduler thread can run without
stalling other processes.

## Why blocking is expensive on a scheduler thread

Blocking a thread in a thread-per-request server delays one request. Blocking a
scheduler thread delays every process assigned to that scheduler, none of which
is related to the work being done.

The cost lands on unrelated callers as tail latency far from the code that
caused it. Moving blocking work to `ProcessSpec::thread` or `schedule = "dirty_io"`
keeps normal schedulers responsive.

## Related

- [Process homes](../guides/process-homes.md) covers choosing a home and what
  counts as a yield point in each home.
- [Process homes contract](../reference/rust-sdk/process-homes.md) defines the
  exact waiting and suspension rules.
- [Performance and scheduling](../guides/performance.md) covers measurement and
  message-shape costs.
