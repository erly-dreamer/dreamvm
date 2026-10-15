# Process homes: choosing where Rust code runs

An Erlang process has exactly one execution model. A DREAM native process has
three, called *process homes*, because Rust code arrives with different needs:
some of it is async, some of it blocks, and some of it reads best as
straight-line code. The home decides which OS resource the process occupies and
what "yielding" means for it.

Picking the wrong home is the most common way to hurt a DREAM application's
latency, so it is worth understanding all three before you need the second one.

The runnable comparison is the
[process-homes example](../../examples/process-homes/), which runs one typed
protocol across all three.

Plain Async, Thread, and Fiber processes start with an empty process dictionary.
They inherit the spawning process's group leader. Services and supervisors
also install proc_lib-style startup metadata before their initializer runs;
see [native child startup](supervision.md#inspect-native-child-startup).

## Async: the default

An async process runs as a Tokio future on the host runtime. This is the
default for `ServiceSpec::typed()` and is created directly with
`ProcessSpec::async_task()`.

Use async processes for services, I/O, network calls, and work that spends
most of its time awaiting asynchronous operations. The body must not block
the thread, because a blocked Tokio worker stalls every other future sharing
it.

```rust
use dreamvm_native::prelude::*;

let async_proc = node.spawn_process_blocking(
    ProcessSpec::async_task(move |mut ctx| async move {
        ctx.ready();
        loop {
            match ctx.recv::<JobProtocol>().await {
                Some(Delivery::Call { msg, from }) => {
                    let _ = ctx.reply(from, JobResult { value: 42 });
                }
                Some(_) => {}
                None => return Ok(()),
            }
        }
    })
)?;
```

Start here unless you have a reason not to.

## Thread: when the work blocks

A thread process owns a dedicated OS worker thread. That makes blocking safe:
CPU-heavy computation, blocking FFI, and third-party libraries that cannot run
under an async runtime all belong here.

Create it with `ProcessSpec::thread()`. Typed service callbacks run on their
Tokio drive task; use a thread receive loop when the body must block or retain
OS-thread affinity.

Thread processes are deliberately scarce. `VmConfig::new().thread_ceiling(n)`
bounds how many may exist, and a spawn past the ceiling fails immediately with
`SpawnError::ThreadPoolSaturated`. An explicit admission limit is more useful
than the alternative, which is discovering the limit as thread exhaustion under
load.

```rust
let thread_proc = node.spawn_process_blocking(
    ProcessSpec::thread(move |mut ctx| {
        ctx.ready();
        loop {
            match ctx.recv::<JobProtocol>() {
                Some(Delivery::Call { msg, from }) => {
                    // Blocking here is fine: this thread is ours.
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    let _ = ctx.reply(from, JobResult { value: 42 });
                }
                Some(_) => {}
                None => return Ok(()),
            }
        }
    })
)?;
```

Note that `ctx.recv()` has no `.await` here; the thread home offers the same
API in blocking form.

## Fiber: Erlang-shaped control flow

A fiber runs on a DREAM scheduler thread with its own coroutine stack. It looks
like blocking code and reads like an Erlang process: receive, compute, call,
receive. Parking a fiber frees the scheduler thread to run other work
instead of holding an OS thread idle.

Use a fiber when the logic is a sequence of steps with waits in between and
expressing it as an async state machine would obscure it, or when you want
Erlang-style message handling without `async`/`await` coloring your call graph.

```rust
let fiber_proc = node.spawn_process_blocking(
    ProcessSpec::fiber(move |fiber| {
        // These look blocking, but they park the fiber and leave the
        // scheduler thread free.
        let msg = fiber.recv::<JobProtocol>();

        let reply = fiber.call(
            echo_pid,
            JobProtocol::Run(41),
            std::time::Duration::from_secs(1),
        )?;

        Ok(())
    })
)?;
```

Only `Fiber` methods yield. `std::thread::sleep`, a synchronous file read, or a
blocking mutex inside a fiber blocks the whole scheduler thread and every
process on it. The home gives you a sequential *style*, not permission to
block. See [Environment and suspension](env-and-suspend.md) for the full set of
yield points.

Fiber bodies return `SelectedNativeExitSource` on failure. Its `stop` and
`shutdown` payloads cross into the scheduler and must be `Encode + Send +
'static`.

## Keep the calling process when entering BEAM

All three homes support `apply` and `apply_fun` under their original pid,
mailbox and dictionary. Generated `#[import(process)]` wrappers decode the
result for you: Async uses `function(&mut ctx).await`, Thread uses
`function_blocking(&mut ctx)`, and Fiber uses `function_fiber(fiber)`. These
calls have no per-call timeout. Generated process imports return caught BEAM
exceptions as values, as do `apply_caught` and `apply_fun_caught`. An uncaught
apply exception terminates the original process.

Plain `#[import]` and `Node::eval` instead create an isolated BEAM caller with
an explicit deadline. For external async Rust, `Node::with_process` lends a
reusable exclusive Async context whose body may borrow local non-Send state.
For serialized service callbacks, prepare `function_prepare(context)` and
return `TypedCallReply::import` or `TypedAction::import`, retaining the original
state while BEAM runs. See [Call BEAM code from Rust](calling-beam-from-rust.md)
for the complete examples and cancellation rules.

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

- [Environment and suspension](env-and-suspend.md) for what counts as a yield
  point in each home.
- [Scheduling and fairness](../concepts/scheduling.md) for why there are three
  homes at all, and why native code must declare its cost.
- [Performance and scheduling](performance.md) for reductions and the cost of
  each home under load.
- [Embedding DREAM](embedding.md) for deciding which Tokio runtime async
  processes run on.
