# Environment and suspension

Two questions come up constantly once Rust code is running inside DREAM: how
does this code reach VM services, and what happens when it needs to wait? This
guide answers both, and explains the one mistake that hurts most: blocking a
thread that other processes are sharing.

## Reaching the VM

Rust code running as a DREAM process needs a way to send messages, set timers,
and watch other processes. It gets one from its context, which both proves the
process's identity and provides access to the VM's effect lane. Capabilities
are passed in rather than reached for globally, so what a piece of code can do
is visible in its signature.

Which context you get depends on where the code runs:

- A typed service handler receives `&mut ServiceContext<'_>`.
- An async process body receives an `AsyncCtx`.
- A thread process body receives a `ThreadCtx`.
- A fiber body receives `&mut Fiber<'_>`.

## `ServiceContext`

`HandleCall` and `handle_cast` implementations get a `ServiceContext`, which
offers non-suspending effects:

- `self_pid()`: this process's own pid.
- `send()` and `send_self()`: queue a message.
- `start_timer()` and `send_after()`: schedule a future message.
- `monitor()` and `demonitor()`: watch another process.

These methods return as soon as the effect is queued; none of them wait. That
is the contract a handler is written against: do a bounded amount of work,
queue whatever effects follow from it, and return. The scheduler thread is
shared, and a handler that overstays delays every process on it.

If a handler needs to wait for something, the wait belongs somewhere else:
either in a process whose home permits it, or behind a message that arrives
later.

## Long-running work

A normal process handler or BIF runs on a scheduler thread. Block it with a
synchronous system call or a heavy computation and you stall every other
process sharing that thread. Choose the offload path that matches the shape of
the work:

- **Typed dirty BIFs:** `#[bif(module = "...", typed, schedule = "dirty_cpu")]`
  or `schedule = "dirty_io"` offloads a bounded typed function to the blocking
  dirty pool, parking only the calling BEAM process until completion. Dirty
  typed BIFs require owned argument types (`Bytes`, `String`, `Vec<u8>`) and
  reject borrowed `&str`, `&[u8]`, `&mut BifCtx`, or `&mut BifEnv` parameters
  at compile time.
- **Untyped `#[bif]` callbacks:** run directly on normal scheduler threads (the
  macro rejects `schedule = "..."` without `typed`) and yield cooperatively
  through `env.suspend(...)` when waiting on host work.
- **Thread processes:** `ProcessSpec::thread` for genuinely blocking or
  thread-affine libraries. The process owns an OS thread, so blocking it is
  safe.
- **Async processes:** `ProcessSpec::async_task` for Tokio-based work that
  suspends with `.await`.

## Yield points in a fiber

A fiber runs on a VM scheduler thread but has its own coroutine stack, which is
what lets it park mid-function and resume later. It parks when you call a
`Fiber` method that waits:

- `fiber.recv::<T>()` and `fiber.recv_timeout(...)`: park until a message
  arrives.
- `fiber.sleep(duration)`: park for a duration.
- `fiber.call(...)`: park until a reply arrives.

Each is a cooperative scheduling point: the scheduler runs other processes
until your fiber's condition is met, then resumes it where it left off.

## The distinction that matters

Async processes and fibers both let you write code that waits, and they are not
interchangeable:

- **Async (`async_task`):** you wait with `.await`, which yields to Tokio.
  Tokio runs outside the VM scheduler, so an async process waiting on I/O never
  holds a scheduler thread.
- **Fiber (`fiber`):** you wait by calling a `Fiber` method. Nothing else
  yields. `std::thread::sleep`, a synchronous file read, or a blocking mutex
  inside a fiber blocks the entire VM scheduler thread and every process on it.

A fiber gives you a sequential *style*, not permission to block. If a fiber has
to do something that only blocks, move that work to a thread process and have
the fiber wait for its reply.

The rule this reduces to: choose the process home that matches how your code
suspends.

## What to read next

- [Process homes](process-homes.md): choosing between the three homes.
- [Native functions](native-functions.md): typed dirty scheduling and untyped
  BIF rules.
- [Performance and scheduling](performance.md): reductions and fairness.
- [Process homes example](../../examples/process-homes/): one protocol across
  all three.
