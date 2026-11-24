# Scheduling and fairness

The BEAM runs millions of processes on a handful of OS threads and still
answers a request that arrived a moment ago. That is not a consequence of
processes being cheap. It is a consequence of the VM being able to take a
thread back.

## Preemption without cooperation

Most concurrency runtimes are cooperative: a task runs until it yields, and a
task that never yields owns its thread until it finishes. Under load, one
expensive operation delays everything sharing that thread, and the delay lands
on whoever was unlucky.

The BEAM charges each process *reductions* for the work it performs and
suspends it when the budget runs out. Nothing in the process asked to yield;
the VM took the thread back. Latency therefore stays bounded by the budget
rather than by the worst-behaved piece of code in the system.

BEAM code can read the per-process budget with
`erlang:system_info(context_reductions)`. DREAM reports 4,000, matching the
pinned OTP release and the budget used by its production scheduler. Libraries
use this value to size work to one scheduler slot; it is a read-only runtime
contract rather than a tuning option.

This is the property that makes the rest of the model usable. Isolation stops a
failure from spreading, and preemption stops a *slow* process from spreading
either.

## Suspending a newly spawned process

`spawn/3` returns the child's pid before that child receives its first
scheduler slot. A caller can suspend the child in that interval. DREAM retains
the suspend hold while it prepares the child's execution state, reports the
child as `suspended`, and runs none of its code until the matching
`resume_process/1` clears the hold and returns the child to the run queue. This
matches the pinned BEAM behavior and lets debugger and tracing code control a
child from its first instruction.

Signals and frame queries accepted in that interval remain attached to the
pending child. They are not consumed as taskless process work. Once activation
installs the execution frame, `process_info(Pid, current_function)` reports the
child's real entry function, including when suspend and resume both happened in
the spawning process's scheduler slot.

## Suspending a process parked in receive

A process already parked in an unbounded `receive` is held too. It reports
`suspended`, accepts incoming messages without running, and preserves their
mailbox order. Suspend holds are nested per suspending process, so only that
process's last matching `resume_process/1` makes the target runnable again.

Being held does not silence signals. A suspended process that traps exits
still converts incoming exits and monitor `'DOWN'` messages into its mailbox
in arrival order; `exit(Pid, kill)` still terminates it immediately; and
`erlang:garbage_collect(Pid)` still collects it and replies, all without
running a single instruction of its code. This matches OTP, where suspension
blocks ordinary execution but system work and signal handling continue.

Timed receives are a current limitation of this guarantee. OTP pauses the
receive timer while the process is suspended and restores its remaining
duration on the last resume. DREAM currently keeps the absolute deadline
running, so a timeout that passes during the hold can be ready immediately
after resume. This plain parked-receive hold matches OTP; code that depends on
a paused `receive ... after` duration does not yet have parity.

## Native code and adaptive fairness

Reduction accounting works because the VM executes BEAM bytecode and native JIT
code at checked loop and call boundaries. Natively compiled Rust BIFs are
opaque until they return, so DREAM monitors them at the boundary:

- A `#[bif]` charges 1 reduction by default and calibrates live scheduler
  reduction costs automatically from observed thread CPU time and input size.
- A BIF whose internal work scales beyond its input can charge explicitly with
  `ctx.charge_bytes`, `ctx.charge_items`, or `ctx.charge_work`.
- When a native call overruns `2 ms`, the scheduler forces an immediate yield on
  return; calls routinely exceeding `1 ms` emit a fairness warning.
- Work that blocks or exceeds sub-millisecond latency belongs on a dirty
  scheduler, an async process, or a dedicated thread process.
- For deterministic simulation (`dreamvm test --sim`), DREAM uses cooperative
  virtual-clock scheduling (`SimCluster` and fixed reduction rules) without
  reading host wall clocks, and shrinks multi-node failure schedules via `ddmin`
  and preemption coalescing. Separate in-process `SandboxedIsolate` instances
  enforce hard reduction caps through `IsolateFuelBudget`.

## Three homes because Rust suspends three ways

The BEAM has one execution model, so an Erlang process needs no choice about
where it runs. Rust arrives with three, and pretending otherwise would mean
picking one and making the other two awkward.

- **Async** code suspends with `.await`, on an executor that is not the VM's.
- **Blocking** code suspends by occupying a thread, which is fine if the thread
  is its own.
- **Sequential** code suspends by waiting on a message, which reads naturally
  and needs a stack to resume onto.

Each process home matches one of these, and choosing correctly is mostly a
matter of matching the home to how your code already waits. A fiber gives you a
sequential *style*, not permission to block; a thread process makes blocking
safe by giving it somewhere private to happen.

The dirty schedulers serve the same purpose for BIFs: a separate pool where
work that would monopolize a normal scheduler thread can take as long as it
needs.

## Why blocking is expensive here specifically

Blocking a thread in a thread-per-request server delays one request. Blocking a
scheduler thread delays every process assigned to it, none of which is related
to the work being done.

The cost is therefore paid by the wrong party, and it shows up as tail latency
somewhere unconnected to the code that caused it. The symptom appears far from
the cause, which is what makes it a hazard rather than a performance note.

## Related

- [Process homes](../guides/process-homes.md) covers the choice in practice.
- [Environment and suspension](../guides/env-and-suspend.md) lists what counts
  as a yield point in each home.
- [Performance and scheduling](../guides/performance.md) covers measurement and
  message-shape costs.
