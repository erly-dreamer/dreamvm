# Choose where Rust code runs

Rust code can run as part of a BEAM function call or as a process with its own
pid and mailbox. Use a BIF for short work that belongs to its caller. Give the
Rust code a process when it needs state, a receive loop, independent failure,
or supervision.

The runnable [`native-counter`](../../examples/native-counter/) and
[`process-homes`](../../examples/process-homes/) examples cover the public
facade described here.

## Pick the smallest suitable home

| Choose | Runs on | Use it when | Keep in mind |
| --- | --- | --- | --- |
| Normal `#[bif]` | The caller's VM scheduler | A short operation belongs inside a BEAM module API | It has no separate pid or mailbox and must not block |
| Dirty `#[bif]` | DREAM's blocking pool during normal VM dispatch | One BIF call performs bounded CPU-heavy or blocking work | Arguments must be owned and cancellation is cooperative |
| `TypedGenServer` | A Tokio host task | A long-lived service owns state and handles typed calls, casts, or info messages | Callbacks are synchronous and follow the gen_server lifecycle |
| `ProcessSpec::async_task` | A Tokio task | The implementation uses async Rust libraries or async I/O | Use `.await`; do not call blocking `Node` methods |
| `ProcessSpec::thread` | A dedicated OS thread | A library blocks, requires thread affinity, or owns blocking FFI state | Each live process consumes one configured thread permit |
| `ProcessSpec::fiber` | A coroutine stack on the VM scheduler | A receive loop benefits from straight-line, blocking-looking control flow | Fiber waits cooperate; ordinary blocking calls still block the scheduler |

The last four choices create ordinary BEAM processes. They receive pids and
mailboxes and participate in links, monitors, registered names, exits, and
supervision. Their execution homes differ; their BEAM-visible identities do
not.

## Keep caller-owned work in a BIF

`#[bif]` exposes Rust code through a BEAM module and function. A normal BIF
runs in the calling BEAM process, using that process's reductions and failure
context. It is not a new process.

A normal BIF accepts `Decode` values and returns an `Encode` value or
`Result<T, Exception>`. Borrowed `&str` and `&[u8]` arguments use `DecodeRef`
and remain valid only until the BIF returns. A decode failure becomes BEAM's
ordinary `badarg` before the body runs. Use raw `Term` arguments or returns
only when the function genuinely needs to inspect or construct a dynamic term;
`decode_arg` and `encode_return` remain available inside that escape hatch.

Add `wants_env = true` and an `&mut dyn EnvOps` argument when the function
needs non-suspending effects such as sending a message, reading its pid, or
arming a timer. This environment cannot wait. A normal BIF must not perform
blocking I/O, wait on a lock or condition variable, or call `Handle::block_on`.
The checked [native extension example](../../examples/native-extension/)
combines typed signatures with `#[resource]` and a typed `#[app_env]` reader.

For longer native work tied to one BIF call, use `schedule = "dirty_cpu"` or
`schedule = "dirty_io"`. During normal VM dispatch, the generated wrapper
decodes its arguments into owned values, returns control to the scheduler, and
passes a `CancelToken` to the work. Check that token at useful boundaries;
DREAM cannot forcibly stop arbitrary Rust or FFI code.

See [Environment and suspension](03-env-and-suspend.md) for BIF signatures,
dirty scheduling, and term ownership. The
[`native-sdk` external consumer](../../tests/external-consumers/native-sdk/src/lib.rs)
compiles normal, environment-aware, and dirty BIFs using only
`dreamvm-native`.

## Start with a typed service for state

`TypedGenServer` is the usual home for a stateful request/reply service. Each
request declares its reply type, and the service implements one
`HandleCall<Request>` per request:

```rust
impl TypedGenServer for Counter {
    type Calls = calls![Increment, Get];
    type Cast = NoMessage;
    type Info = NoMessage;

    fn handle_foreign(&mut self, _term: TermRef<'_>) -> TypedAction {
        TypedAction::Continue
    }
}

impl HandleCall<Increment> for Counter {
    fn handle_call(&mut self, request: Increment) -> TypedCallReply<Count> {
        self.value += request.by;
        TypedCallReply::Reply(Count { value: self.value })
    }
}
```

Spawn the service from a `Node` and call through the VM-scoped handle:

```rust
let counter = node.spawn_typed_gen_server_blocking(name, Counter { value: 0 })?;
let count = counter.call_blocking(
    Increment { by: 1 },
    std::time::Duration::from_secs(2),
)?;
```

The complete program in
[`examples/native-counter`](../../examples/native-counter/) compiles and runs
without an OTP code path. The
[`supervised-counter`](../../examples/supervised-counter/) example uses the
same typed-service API from Elixir and lets an Elixir supervisor restart it.

Typed callbacks run synchronously on the service's Tokio drive task. Keep the
state update itself bounded. When only the reply needs asynchronous work,
return `TypedCallReply::defer(future)`: the service continues handling messages
and DREAM sends the future's typed result through the original call alias. Use
an async process when the whole receive loop is asynchronous, or a thread
process for blocking integration. Implement `GenServer` when callbacks need raw
`EtfTerm`, gen-call envelopes, or system-message access; it is available from
the same process module and prelude and starts through `Node::spawn_gen_server`.

## Use an async process for async Rust

`ProcessSpec::async_task` accepts an async body. Its mailbox receive is an
ordinary await, so waiting does not occupy the VM scheduler:

```rust
let spec = ProcessSpec::async_task(name, move |mut ctx| async move {
    while let Some(delivery) = ctx.recv::<Command>().await {
        handle(delivery).await?;
    }
    Ok(())
});

let worker = node.spawn_process_blocking(spec)?;
```

Call `ctx.ready()` after initialization when the body does work before its
first receive. Otherwise, the first receive acknowledges that initialization
completed. Compose receive timeouts with `tokio::time::timeout`.
`AsyncCtx::try_recv` inspects queued work without waiting and distinguishes an
empty mailbox from a closed one.

DREAM uses Tokio rather than replacing it. By default, each `Dream` owns a
Tokio runtime. An async application can lend its runtime with
`DreamConfig::tokio_handle`; the lent runtime must outlive the VM.

## Use a bounded thread for blocking work

`ProcessSpec::thread` gives a blocking integration its own OS thread:

```rust
let spec = ProcessSpec::thread(name, move |mut ctx| {
    ctx.ready();
    while let Some(delivery) = ctx.recv::<Command>() {
        handle_with_blocking_library(delivery)?;
    }
    Ok(())
});

let worker = node.spawn_process_blocking(spec)?;
```

`ThreadCtx::recv` blocks that process's thread. `recv_timeout` provides a
bounded wait. Blocking `Node` call, send, and eval methods also belong on an
ordinary OS thread.
`ThreadCtx::try_recv` provides the same nonblocking mailbox poll as the async
home.

Each live thread process consumes one permit from
`DreamConfig::thread_ceiling`. A spawn past the ceiling returns
`SpawnProcessError::PoolSaturated`; DREAM neither queues the process nor
creates an unbounded fallback thread.

## Use a fiber for scheduler-coupled control flow

`ProcessSpec::fiber` runs a sequential body on a VM-owned coroutine stack:

```rust
let spec = ProcessSpec::fiber(name, move |fiber| {
    loop {
        match fiber.recv::<Command>() {
            Delivery::Info(Command::Stop) => return Ok(()),
            Delivery::Foreign(_) => continue,
            delivery => handle(delivery)?,
        }
    }
})
.stack_size(128 * 1024);

let worker = node.spawn_process_blocking(spec)?;
```

`Fiber` methods such as `recv`, `recv_for`, `sleep`, `send`, and `call` park
the coroutine and let the scheduler run another process. A blocking system
call, `std::thread::sleep`, or blocking FFI call does not cooperate and blocks
the scheduler. Put that work on a thread process; use an async process for an
async library.
`Fiber::try_recv` yields once so the scheduler can inspect the mailbox, but it
never waits for a message that was not already queued.

Every application-facing process context also provides typed `send` for pids
and registered names, plus pid `link`, `unlink`, `monitor`, and `demonitor`.
Async contexts await lifecycle results; thread and fiber contexts keep their
blocking-looking style. The operations share `ProcessMonitor` and
`ProcessEffectError`, including a typed `NoProcess` link failure, idempotent
unlink, and BEAM's immediate `DOWN ... noproc` behavior for a dead local
monitor target. Remote pids use Erlang distribution on a named BEAM runtime; a
runtime without distribution reports `RemoteUnsupported`.

Each context also exposes the same one-shot timer quartet: `start_timer`,
`send_after`, `read_timer`, and `cancel_timer`. Timers stay on the scheduler's
wheel; async and thread bodies never receive direct access to scheduler state.
Use a Rust `Duration` for the delay and remaining time.

Each context also provides `monitor_nodes`. It arms typed
`Delivery::NodeUp` and `Delivery::NodeDown` classification before returning a
connected-node snapshot, so a connection racing the subscription may be
reported twice but cannot fall through the gap.

Fibers are experimental. Each fiber is pinned to the scheduler thread that
first polls it and uses a finite stack, which defaults to 1 MiB. The stack
cannot migrate for load balancing. Size it for recursion and large frames, and
keep values that cross a fiber wait owned. See
[Environment and suspension](03-env-and-suspend.md) for the ownership rules
and [Known interop issues](known-issues.md) for the current effect-surface
gaps.

## Understand startup and runtime ownership

The smallest Rust-only VM is explicit:

```rust
let dream = Dream::start_blocking(DreamConfig::new())?;
let node = dream.node();
```

`DreamConfig::new()` starts one local scheduler with an empty BEAM code path.
It does not implicitly install OTP, Elixir, distribution, EPMD, or signal
handling. Typed services, async processes, thread processes, fibers, and
Rust-authored supervisors work in this configuration. Add a `RuntimeBundle` or
filesystem library directories only when the application needs BEAM modules.

This runtime-content choice does not yet remove the unused interpreter and OTP
support code from the compiled Rust dependency graph. See
[Known limitations](../known-limitations.md) when executable size matters.

The execution resources belong to the `Dream` instance:

- the VM owns its scheduler thread and process table;
- typed services and async processes use the configured Tokio runtime;
- thread processes use dedicated, admission-controlled OS threads;
- fibers run on the VM scheduler.

`Dream::start`, `Node::spawn_*`, `Node::spawn_supervisor`, and `Dream::stop`
are async. Their explicit `*_blocking` twins wait on OS threads and must not run
on a Tokio worker. The [embedding guide](14-embedding.md) shows both owned and
lent Tokio runtimes.

## Plan process shutdown explicitly

A `ProcessHandle` is a VM-scoped routing handle, not an ownership guard.
Dropping it does not stop the process. A process normally stops by returning
from its body, returning a stop action from a typed callback, receiving an
application stop message, following a link, or participating in VM shutdown.
Supervisors apply their restart policy to the resulting exit reason.

Cancellation depends on the home:

- a killed fiber is unwound and dropped on its scheduler thread;
- async and thread processes learn that their pid was torn down when mailbox
  receive returns `None`, and their bodies must then return promptly;
- DREAM cannot interrupt a thread blocked inside arbitrary Rust or FFI code;
- dropping a pending `Node::call` future cancels the caller's wait, not the
  target process;
- dirty BIF cancellation only sets its `CancelToken`.

Call `Dream::stop` for bounded graceful shutdown. Dropping `Dream` performs
immediate teardown instead. [Failures, exits, and cancellation](05-lifecycle.md)
covers init acknowledgement, timeouts, panics, links, and restart behavior.

## Supervise long-lived process homes

Use `Child::process` for async, thread, or fiber children. It accepts a factory
because every restart needs a fresh `ProcessSpec` and a fresh `FnOnce` body:

```rust
let child = Child::process(worker_id, move || {
    ProcessSpec::thread(worker_name.clone(), move |mut ctx| {
        ctx.ready();
        run_blocking_worker(&mut ctx)
    })
})
.restart(RestartType::Transient);

let supervisor = node.spawn_supervisor_blocking(
    SupervisorSpec::new().child(child),
)?;
```

`Node::spawn_supervisor` returns a VM-scoped `SupervisorHandle` after every
initial child has acknowledged initialization. It can add, terminate, restart,
delete, and inspect named children while retaining the ordinary process-handle
methods. If an initial child fails, startup returns a typed
`SpecError::StartFailed` after rolling back the partial tree. Omit `strategy`
for the default `OneForOne`; named-child trees can also choose `OneForAll` or
`RestForOne`. The
[`process-homes`](../../examples/process-homes/) test exercises all three bare
homes, a linked exit, a supervisor restart, thread admission, and a no-OTP
runtime through this public API.

Measure an application workload before moving a hot path between homes. See
[Performance](15-performance.md) for the costs each boundary introduces.
