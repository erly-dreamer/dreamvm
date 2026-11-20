# Process homes: choosing where Rust code runs

An Erlang process has exactly one execution model. A DREAM native process has
three, called *process homes*, because Rust code arrives with different needs:
some of it is async, some of it blocks, and some of it reads best as
straight-line code. The home decides which OS resource the process occupies and
what "yielding" means for it. To the rest of the VM all three look the same: a
pid with a mailbox that can be linked, monitored, named, and supervised.

Picking the wrong home is the most common way to hurt a DREAM application's
latency, so it is worth understanding all three before you need the second one.
The runnable comparison is the
[process-homes example](../../examples/process-homes/), which runs one typed
protocol across all three.

The examples below share this protocol: a `Job` call whose reply is a
`JobResult`.

```rust
use dreamvm_native::prelude::*;

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(JobResult)]
struct Job {
    input: i64,
}

#[derive(Encode, Decode)]
#[term(tuple)]
struct JobResult {
    value: i64,
}
```

## Async: the default

An async process runs as a Tokio future on the VM's runtime. Create one with
`ProcessSpec::async_task`; typed services run the same way.

Use async processes for services, I/O, network calls, and work that spends
most of its time awaiting. The body must not block its thread, because a
blocked Tokio worker stalls every other future sharing it.

```rust,no_run
# use dreamvm_native::prelude::*;
# #[derive(Encode, Decode, Request)] #[term(tuple)] #[reply(JobResult)]
# struct Job { input: i64 }
# #[derive(Encode, Decode)] #[term(tuple)] struct JobResult { value: i64 }
# fn main() -> Result<(), Box<dyn std::error::Error>> {
# let vm = Vm::start_blocking(VmConfig::new())?;
# let node = vm.node();
let async_proc = node.spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
    while let Some(delivery) = ctx.recv::<Job>().await {
        if let Delivery::Call { msg, from } = delivery {
            let _ = ctx.reply(from, JobResult { value: msg.input * 2 });
        }
    }
    Ok(())
}))?;
# Ok(()) }
```

Start here unless you have a reason not to.

## Thread: when the work blocks

A thread process owns a dedicated OS thread. That makes blocking safe:
CPU-heavy computation, blocking FFI, and libraries that cannot run under an
async runtime all belong here. Create it with `ProcessSpec::thread`.

Thread processes are deliberately scarce. `VmConfig::thread_ceiling(n)` bounds
how many may exist, and a spawn past the ceiling fails immediately with
`SpawnError::ThreadPoolSaturated`. An explicit admission limit is more useful
than discovering the limit as thread exhaustion under load.

```rust,no_run
# use dreamvm_native::prelude::*;
# #[derive(Encode, Decode, Request)] #[term(tuple)] #[reply(JobResult)]
# struct Job { input: i64 }
# #[derive(Encode, Decode)] #[term(tuple)] struct JobResult { value: i64 }
# fn main() -> Result<(), Box<dyn std::error::Error>> {
# let vm = Vm::start_blocking(VmConfig::new())?;
# let node = vm.node();
let thread_proc = node.spawn_process_blocking(ProcessSpec::thread(|mut ctx| {
    ctx.ready();
    while let Some(delivery) = ctx.recv::<Job>() {
        if let Delivery::Call { msg, from } = delivery {
            // Blocking here is fine: this thread belongs to the process.
            std::thread::sleep(std::time::Duration::from_millis(20));
            let _ = ctx.reply(from, JobResult { value: msg.input * 2 });
        }
    }
    Ok(())
}))?;
# Ok(()) }
```

`ctx.recv()` has no `.await` here; the thread home offers the same operations
in blocking form.

## Fiber: Erlang-shaped control flow

A fiber runs on a DREAM scheduler thread with its own coroutine stack. It looks
like blocking code and reads like an Erlang process: receive, compute, call,
receive. Parking a fiber frees the scheduler thread to run other work instead
of holding an OS thread idle.

Use a fiber when the logic is a sequence of steps with waits in between, and an
async state machine would obscure it, or when you want Erlang-style message
handling without `async`/`await` spreading through your call graph.

```rust,no_run
# use dreamvm_native::prelude::*;
# use std::time::Duration;
# #[derive(Encode, Decode, Request)] #[term(tuple)] #[reply(JobResult)]
# struct Job { input: i64 }
# #[derive(Encode, Decode)] #[term(tuple)] struct JobResult { value: i64 }
# fn main() -> Result<(), Box<dyn std::error::Error>> {
# let vm = Vm::start_blocking(VmConfig::new())?;
# let node = vm.node();
# let doubler = node.spawn_process_blocking(ProcessSpec::fiber(|_| Ok(())))?;
# let doubler = doubler.pid().clone();
let fiber_proc = node.spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
    // These look blocking, but they park the fiber and leave the
    // scheduler thread free.
    if let Delivery::Call { msg, from } = fiber.recv::<Job>() {
        let doubled = fiber
            .call(doubler, Job { input: msg.input }, Duration::from_secs(1))
            .map_err(|error| FiberExit::stop(error.to_string()))?;
        let _ = fiber.reply(from, doubled);
    }
    Ok(())
}))?;
# Ok(()) }
```

Only `Fiber` methods yield. `std::thread::sleep`, a synchronous file read, or a
blocking mutex inside a fiber blocks the whole scheduler thread and every
process queued on it. The home gives you a sequential *style*, not permission
to block. A fiber body returns `Err(FiberExit)` to exit with a reason.

## Keep the calling process when entering BEAM

Async and fiber processes can run an exported BEAM function under their own
pid, mailbox, and process dictionary with `apply`, or `apply_caught` to get a
BEAM exception back as a value. Generated `#[import(process)]` wrappers decode
the result for you: Async uses `function(&mut ctx).await`, Thread uses
`function_blocking(&mut ctx)`, and Fiber uses `function_fiber(fiber)`. These
calls have no per-call timeout because they belong to the original process.

Plain `#[import]` and `Node::eval` instead create an isolated BEAM caller with an
explicit deadline. See [Call BEAM code from Rust](calling-beam-from-rust.md)
for complete examples.

## Choosing

| Home | Use it when | Cost |
| --- | --- | --- |
| **Async** (default) | I/O, services, high process counts | Shares Tokio workers; must not block |
| **Thread** | Blocking FFI, heavy CPU work | One OS thread each; bounded by `thread_ceiling` |
| **Fiber** | Sequential logic with waits, Erlang-style receive | Fixed stack; only `Fiber` methods yield |

A useful rule: choose the home that matches how your code suspends. Code that
suspends with `.await` belongs in async. Code that suspends by blocking a
thread belongs in a thread. Code that suspends on messages and replies belongs
in a fiber.

## What to read next

- [Choose where native Rust runs](../reference/rust-sdk/process-homes.md): the
  complete contract for each home.
- [Environment and suspension](env-and-suspend.md) for what counts as a yield
  point in each home.
- [Scheduling and fairness](../concepts/scheduling.md) for why there are three
  homes at all, and why native code must declare its cost.
- [Performance and scheduling](performance.md) for the cost of each home under
  load.
- [Embedding DREAM](embedding.md) for choosing which Tokio runtime async
  processes run on.
