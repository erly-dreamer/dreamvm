# Scheduling and fairness

A BEAM process can wait for a message while another process uses the same
operating system (OS) thread. In Erlang and Elixir the VM manages that handoff.
When you bring a Rust function into the VM, how it waits determines whether
other processes on that scheduler can keep running.

## Preemption without cooperation

The VM accounts for bytecode work in units called *reductions*. When a
runnable process uses its budget, the scheduler can give another process a
turn. An Erlang loop therefore doesn't need an explicit yield. The budget
measures work, so it doesn't promise a turn will finish in a fixed number of
milliseconds.

DREAM defaults to 4,000 reductions per turn. Set `vm.slice_reductions` to
800 and Erlang's `erlang:system_info(context_reductions)` reports 800.
Adjusting the budget on a running VM with Rust's `Node::set_slice_reductions`
also changes what Erlang sees.

## Native code and adaptive fairness

DREAM can check the budget while running BEAM code. A normal Rust built-in
function (BIF) keeps the scheduler thread until it returns, so even a process
that has used its budget can hold up the next turn.

A function declared with `#[bif]` starts with a default charge of one
reduction. DREAM uses observed thread CPU time and input size to calibrate
the charge. A function can also report work with `ctx.charge_bytes`,
`ctx.charge_items`, or `ctx.charge_work`. Charging more brings the next
yield closer once the call returns.

DREAM records a slice overrun when a turn runs past 2 ms. Repeated slow
native calls can trigger a fairness warning around 1 ms of CPU time. Move
expensive or blocking calls to a separate worker pool (a dirty scheduler).
In deterministic simulation, fixed reduction rules and a virtual clock let
the scheduler replay a run without relying on host timing.

## Three homes because Rust suspends three ways

A Rust process has a pid and a mailbox whichever *home* runs its body. A
sender can use the same protocol with all three. Choose the home by looking
at the operation that makes the receiver wait.

- **Async** (`ProcessSpec::async_task`) suits an HTTP client or timer. DREAM
  polls the future on a scheduler thread, and Tokio supplies I/O and timers.
  An `.await` that returns pending frees the scheduler. An already-ready
  future continues in the same poll.
- **Thread** (`ProcessSpec::thread`) suits a synchronous library that blocks
  the calling thread. The process gets a dedicated OS thread, and
  `thread_ceiling` limits how many can run at once.
- **Fiber** (`ProcessSpec::fiber`, with the `fiber` feature) suits a sequential
  protocol. A mailbox receive can park the Rust stack and let another process
  run until a message arrives.

## Why blocking is expensive on a scheduler thread

If a fiber calls a blocking database client, even a process with its reply
already queued can end up waiting for the database. A fiber receive hands the
thread back to the scheduler. A blocking system call keeps it occupied.

For a blocking client with a mailbox, use a thread process. For a bounded
blocking I/O operation called directly from BEAM, a dirty I/O BIF can run the
work on a separate pool. The [process homes contract](../reference/rust-sdk/process-homes.md)
spells out which operations can park each kind of caller.

## Related

- [Process homes](../guides/actors/04-process-homes.md) walks through choosing a home for a Rust worker.
- [Performance and scheduling](../guides/observability-and-debugging/02-profiling-and-tuning.md) covers measuring scheduler and message costs.
- The [BEAM compatibility matrix](../reference/beam-compat-matrix.md) covers explicit process suspension and receive timeouts.
