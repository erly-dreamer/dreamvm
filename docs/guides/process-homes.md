# Process homes: choosing where Rust code runs

Every native Rust actor in DREAM has a `Pid`, a mailbox, links, monitors, and
supervision support, while running in one of three execution contexts called
**process homes**: `Async`, `Thread`, or `Fiber`. Choosing the home that matches
how your code waits keeps VM schedulers responsive under load.

For a runnable pipeline combining all three homes with bounded thread admission
and linked exit recovery, see
[`examples/03-rust-process-homes/`](../../examples/03-rust-process-homes/).

The snippets below share a minimal request/reply protocol:

```rust
use dreamvm::prelude::*;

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

## Quick comparison

| Home | Constructor | Context type | Best fit | Yield rule |
| --- | --- | --- | --- | --- |
| **Async** (default) | `ProcessSpec::async_task` or `ServiceSpec::typed` | `AsyncCtx` / `&mut ServiceContext<'_>` | Network I/O, high actor counts, stateful services | Polled on a VM scheduler thread in a Tokio context; suspend with `.await` and never block synchronously |
| **Thread** | `ProcessSpec::thread` | `ThreadCtx` | Heavy synchronous CPU work, blocking C FFI, synchronous libraries | Owns a dedicated OS thread bounded by `VmConfig::thread_ceiling` |
| **Fiber** | `ProcessSpec::fiber` (`fiber` feature) | `&mut Fiber<'_>` | Sequential multi-step workflows that read clearest without `async` | Yield through `Fiber` methods (`recv`, `call`, `sleep`); never call blocking OS sleeps or I/O |

## Async: the default home

`ProcessSpec::async_task` (and `TypedGenServer`) polls the actor's future on a
DREAM scheduler thread inside an active Tokio runtime context. Start here for
services, database or HTTP clients, and actors that spend most of their lifetime
awaiting messages or async I/O. While the future is suspended at `.await`, the
scheduler thread runs other actors; synchronous blocking inside a poll step
stalls the scheduler thread directly.

```rust
# use dreamvm::prelude::*;
# #[derive(Encode, Decode, Request)] #[term(tuple)] #[reply(JobResult)]
# struct Job { input: i64 }
# #[derive(Encode, Decode)] #[term(tuple)] struct JobResult { value: i64 }
# fn main() -> Result<(), Box<dyn std::error::Error>> {
# let vm = Vm::start_blocking(VmConfig::new())?;
# let node = vm.node();
let async_proc = node.spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
    while let Some(delivery) = ctx.recv::<Job>().await {
        if let Delivery::Call { msg, from } = delivery {
            let _ = ctx.reply(from, JobResult { value: msg.input.saturating_mul(2) });
        }
    }
    Ok(())
}))?;
# let _ = async_proc;
# assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
# Ok(()) }
```

When an existing Tokio task needs a temporary `Pid` and mailbox to exchange
messages or borrow local `!Send` data without spawning a separate actor, pass an
`async |ctx|` closure to `Node::with_process`:

```rust
# use dreamvm::prelude::*;
# #[tokio::main]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
# let vm = Vm::start(VmConfig::new()).await?;
# let node = vm.node();
let scoped_pid = node.with_process(async |ctx| ctx.self_pid()).await?;
# let _ = scoped_pid;
# assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
# Ok(()) }
```

## Thread: bounded OS threads for blocking work

`ProcessSpec::thread` assigns the actor an OS thread from an admission-bounded
pool so synchronous compression, PDF parsing, or blocking FFI libraries can run
without stalling VM schedulers.

Configure `VmConfig::thread_ceiling(n)` to cap concurrent `Thread` actors
(`Async` and `Fiber` actors consume zero thread permits). Spawning past the
ceiling returns `SpawnError::ThreadPoolSaturated { ceiling }` immediately so
overload surfaces as an explicit backpressure error:

```rust
# use dreamvm::prelude::*;
# #[derive(Encode, Decode, Request)] #[term(tuple)] #[reply(JobResult)]
# struct Job { input: i64 }
# #[derive(Encode, Decode)] #[term(tuple)] struct JobResult { value: i64 }
# fn main() -> Result<(), Box<dyn std::error::Error>> {
let vm = Vm::start_blocking(VmConfig::new().thread_ceiling(4))?;
let node = vm.node();

let thread_proc = node.spawn_process_blocking(ProcessSpec::thread(|mut ctx| {
    ctx.ready();
    while let Some(delivery) = ctx.recv::<Job>() {
        if let Delivery::Call { msg, from } = delivery {
            std::thread::sleep(std::time::Duration::from_millis(10));
            let _ = ctx.reply(from, JobResult { value: msg.input.saturating_mul(2) });
        }
    }
    Ok(())
}))?;
# let _ = thread_proc;
# assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
# Ok(()) }
```

## Fiber: sequential workflows on coroutine stacks

Enabled by the `fiber` Cargo feature (included in `full`), `ProcessSpec::fiber`
runs on a VM scheduler thread with a dedicated coroutine stack. Calls to
`fiber.recv`, `fiber.recv_timeout`, `fiber.call`, and `fiber.sleep` park the
fiber's stack and return the scheduler thread to other actors immediately:

```rust,no_run
use dreamvm::prelude::*;
use std::time::Duration;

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

fn spawn_coordinator(
    node: &Node,
    hasher_pid: Pid,
) -> Result<ProcessHandle, Box<dyn std::error::Error>> {
    let coordinator = node.spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
        if let Delivery::Call { msg, from } = fiber.recv::<Job>() {
            let result = fiber
                .call(hasher_pid, Job { input: msg.input }, Duration::from_secs(1))
                .map_err(|_| ProcessExit::stop(atom("upstream_failed")))?;
            let _ = fiber.reply(from, result);
        }
        Ok(())
    }))?;
    Ok(coordinator)
}
```

### Fiber versus async suspension rules

`Async` and `Fiber` both run on VM scheduler threads and yield differently:

- In **`Async`**, `.await` suspends the future (using Tokio's reactor for
  timers and async I/O) and returns the scheduler thread to other ready actors
  until woken. Never call blocking OS sleeps or synchronous I/O inside an
  `Async` body, because its poll step runs on a VM scheduler thread.
- In **`Fiber`**, **only `Fiber` methods yield**. Calling `std::thread::sleep`,
  blocking file I/O, or a contended `std::sync::Mutex` inside a fiber blocks the
  underlying VM scheduler thread and delays every actor sharing it. Move
  blocking calls to a `Thread` actor (or a `dirty_cpu` / `dirty_io` typed BIF
  when called from BEAM) and let the `Async` or `Fiber` actor await the reply.

## Reaching VM services from `ServiceContext`

Inside `TypedGenServer` (`HandleCall` and `handle_cast`), DREAM passes
`&mut ServiceContext<'_>`. Its methods return without suspending the service:
live local sends join the current turn's outgoing buffer (remote or dead
destinations route or drop directly), timers hand off to the timer owner, and
monitors submit their signal; none of them waits for another actor to act:

- `self_pid()` and `node()`: inspect this actor's `Pid` or clone the `Node`
  handle.
- `send(...)` and `send_self(...)`: send a message to another destination or
  this actor's own mailbox.
- `start_timer(...)` and `send_after(...)`: schedule future timer messages.
- `monitor(...)` and `demonitor(...)`: watch peers for `Delivery::Down` /
  `handle_info` notifications.
- `take_reply_to()`: extract the current call's `ReplyTo` token for deferred
  background replies (`TypedCallReply::NoReply`).
- `resource_owner()`: lend this service's owner capability to
  `Resource::new_owned`.

Keep synchronous `TypedGenServer` turns short; move multi-millisecond CPU or
blocking I/O to a `Thread` actor or the Tokio blocking pool
(`tokio::task::spawn_blocking`), and yielding I/O to an async task replying
via `ReplyTo` or a dirty-scheduled `#[bif(typed, schedule = "dirty_cpu")]`
helper.

## Preserving caller identity when entering BEAM

All three `ProcessSpec` homes (`Async`, `Thread`, and `Fiber`) can execute an
exported BEAM function directly under their own `Pid`, mailbox, and process
dictionary via `ctx.apply` / `ctx.apply_caught` (or `fiber.apply` /
`fiber.apply_caught`) and generated `#[import(process)]` wrappers: `func(&mut ctx).await`
in `Async`, `func_blocking(&mut ctx)` in `Thread`, and `func_fiber(fiber)` in
`Fiber`. Plain `#[import]` and `Node::eval` instead spawn an isolated
short-lived caller with an explicit timeout. See
[Call BEAM code from Rust](calling-beam-from-rust.md).

## Reentrant Rust calls inside a BEAM process

When BEAM code needs to call Rust and let that Rust function call back into
BEAM, suspend on timers, or perform `$gen_call` requests as the same process,
use a same-pid reentrant `#[bif(typed)]` function taking one of three branded
contexts from `dreamvm::bif`:

- `Async`: `async fn f(cx: &mut BifAsyncCtx<'_>, ...)` (default for `async fn`)
- `Fiber`: `#[bif(typed, schedule = "fiber")] fn f(cx: &mut BifFiberCtx<'_>, ...)` (requires the `fiber` feature)
- `Thread`: `#[bif(typed, schedule = "thread")] fn f(cx: &mut BifThreadCtx<'_>, ...)`

### Unified cross-language call stack

A reentrant BIF shares a single cross-language call stack with its calling BEAM
process (`Pid`). A process can nest `BEAM -> Async/Fiber/Thread reentrant BIF ->
BEAM` calls arbitrarily up to the activation depth limit (`64` active frames;
entering a 65th frame raises `error:system_limit` before decoding arguments).

Every Rust and BEAM frame on that stack observes the same `self()` (`cx.pid()`)
and the same process dictionary (`cx.pdict_get` and `cx.pdict_put`). If an
inner BEAM call raises an uncaught `error`, `exit`, or `throw`, propagating
`Err(BifCallError::Raised(...))` with `?` runs Rust destructors as the frame
unwinds and re-raises the original exception and stacktrace into the BEAM
caller. See [the process homes contract](../reference/rust-sdk/process-homes.md#same-pid-reentrant-bif-homes-bifasyncctx-biffiberctx-bifthreadctx)
for complete signatures and error rules.

### Explicit demand-driven mailbox behavior

Unlike `ProcessSpec` actors, reentrant BIFs do not read from the caller's
BEAM mailbox: `recv()` and `try_recv()` are intentionally absent from
`BifAsyncCtx`, `BifFiberCtx`, and `BifThreadCtx`. Unread mailbox messages and
any in-progress BEAM `receive` scan cursor stay intact across `apply`, `call`,
and `sleep` suspensions.

When a reentrant BIF calls `cx.call(dest, req, timeout)`, the runtime uses an
alias-tagged `$gen_call` wait (`[alias | Ref]` and `{Ref, Reply}`) that
intercepts only its own reply or monitor down signal without disturbing
unrelated messages in the process mailbox.

### Hibernation (`erlang:hibernate/0` vs `erlang:hibernate/3`)

When a process calls into BEAM from inside a reentrant BIF, the two OTP
hibernation forms behave differently:

- **`erlang:hibernate/0`** compacts the process heap while keeping all parked
  Rust caller frames (`Async`, `Fiber`, and `Thread`) intact. When a message
  wakes the process, execution resumes cleanly back up the cross-language call
  stack.
- **`erlang:hibernate/3`** first validates its third argument up to `256`
  cons cells: a non-list tail encountered before `256` cons cells raises
  `error:badarg`, while exceeding `256` cons cells (even if followed by a
  non-list tail) raises `error:system_limit`. Once validated, it cancels and
  drops all parked Rust frames before compacting the heap: Rust RAII
  destructors run, any persistent `1 MiB` fiber stack quota is refunded
  immediately, and active `Thread` workers observe `BifCallError::Cancelled` so
  they can exit and release their pool permits (before OS thread-local
  destructors run). When a message arrives later, the process wakes directly
  into the target `Module:Function/Arity`.

## What to read next

- [`03-rust-process-homes`](../../examples/03-rust-process-homes/): end-to-end
  ingestion pipeline across `Async`, `Thread` (`thread_ceiling(1)`), and
  `Fiber` (`trap_exit`).
- [Process homes contract](../reference/rust-sdk/process-homes.md): complete
  method signatures, waiting rules, and `Node::with_process` details.
- [Scheduling and fairness](../concepts/scheduling.md) and
  [Performance and scheduling](performance.md): reduction budgets, adaptive BIF
  accounting, and home costs under load.
