# Where Rust code runs

DREAM can call a Rust function inside a BEAM process, or give Rust code a
process of its own. Choose a process home for each kind of work: a typed service
for request/reply state, a Tokio task for async libraries, an OS thread for
blocking code, or a scheduler fiber for straight-line receive loops.

If you are new to the BEAM process model, start with
[Coming from Rust](11-coming-from-rust.md). The runnable
[`process-homes` example](../../examples/process-homes/) shows the three bare
process homes in one supervision tree.

## Inline calls are not processes

A BIF is Rust code called while a BEAM process is running. It uses that
process's reductions, heap, and failure context; it does not receive a new pid
or mailbox.

`#[bif]` supports two dispatch shapes:

- A synchronous function receives terms and returns a term or exception. Pure
  functions use the bare entry and do not construct an `Env`.
- An outcome-aware entry can use `BifEnv`, raise, or return a trap for work that
  completes later. `NativeOutcome` is the interpreter's dispatch protocol, not
  an application-facing process API.

`BifEnv` is deliberately non-suspending. A BIF that waits must return a trap so
the dispatcher can run another process; it must not park the scheduler thread.
See [Environment and suspension](03-env-and-suspend.md) for the capability and
borrowing rules.

Use an inline call for a small operation that naturally belongs to its caller.
Use a process when the Rust code needs its own state, mailbox, lifecycle, or
supervision relationship.

## Choose a process home

| API | Runs on | Good fit | Main constraint |
| --- | --- | --- | --- |
| `TypedGenServer` | Tokio host task | Stateful request/reply services | Callback-shaped lifecycle |
| `ProcessSpec::async_task` | Tokio task | Async I/O and async Rust libraries | The body is async |
| `ProcessSpec::thread` | Dedicated OS thread | Blocking libraries, FFI, thread-affine state | Concurrent processes are capped |
| `ProcessSpec::fiber` | VM scheduler on a coroutine stack | Sequential, blocking-looking mailbox loops | Experimental and pinned to one scheduler |

These processes all receive ordinary BEAM pids and mailboxes. Links, monitors,
registered names, exit reasons, and supervisor relationships use the same
process table as BEAM code. Their authoring and scheduling APIs differ, and a
typed service has gen_server callbacks that the bare homes do not.

### Typed services

Start with `TypedGenServer` when the work looks like a service with state and a
request protocol. Each request type declares its reply, and each
`HandleCall<Request>` implementation updates the service state:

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

let counter = node.spawn_typed_gen_server(name, Counter { value: 0 })?;
let count = counter.call_blocking(Increment { by: 1 })?;
```

The complete, compiled version is in
[`examples/native-counter`](../../examples/native-counter/). Use the lower-level
`host::GenServer` API when a service needs direct `EtfTerm`, gen_call envelope,
or system-message access.

A typed service runs outside the scheduler thread on DREAM's Tokio runtime. It
still has a scheduler-owned pid and mailbox; effects cross back through the
host-runtime bridge. It provides the gen_server lifecycle, including typed
calls, casts and info messages, timeouts, system messages, and termination.

### Async tasks

Use `ProcessSpec::async_task` when the implementation already uses async Rust:

```rust
let spec = ProcessSpec::async_task(name, move |mut ctx| async move {
    while let Some(delivery) = ctx.recv::<Command>().await {
        // Handle the message and await other async work.
        handle(delivery).await?;
    }
    Ok(())
});

let worker = node.spawn_process(spec)?;
```

The body is a Tokio task. Waiting on `ctx.recv().await` or another async
operation does not occupy the VM scheduler thread. Call `ctx.ready()` when
initialization completes before the first receive; otherwise the first receive
acknowledges readiness.

DREAM does not replace Tokio. `Dream` creates a Tokio runtime by default, or
`DreamConfig::tokio_handle` lets an application lend an existing runtime. A
lent runtime must outlive the `Dream` instance.

### OS threads

Use `ProcessSpec::thread` for APIs that really block:

```rust
let spec = ProcessSpec::thread(name, move |mut ctx| {
    ctx.ready();
    while let Some(delivery) = ctx.recv::<Command>() {
        handle_with_blocking_library(delivery)?;
    }
    Ok(())
});

let worker = node.spawn_process(spec)?;
```

Each live thread-home process owns an OS thread. Configure the admission limit
with `DreamConfig::thread_ceiling`. Once that many thread processes are live,
another spawn returns `SpawnProcessError::PoolSaturated`; it is not queued and
DREAM does not create an unbounded fallback thread.

Thread bodies use blocking mailbox methods such as `recv` and `recv_timeout`.
The `Node` handle also provides blocking call and eval variants for code already
running on a blocking thread.

### Scheduler fibers

Use `ProcessSpec::fiber` for a small, sequential loop that benefits from
blocking-looking control flow:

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

let worker = node.spawn_process(spec)?;
```

The body runs on a VM-owned coroutine stack. `Fiber` operations such as
`recv`, `recv_for`, `sleep`, `send`, and `call` cooperate with the scheduler;
a wait parks the fiber and lets another process run. An ordinary blocking
system call does not cooperate and would block that scheduler, so move such
work to a thread process. Async libraries usually belong in an async process.

Fibers are pinned to the scheduler thread that first polls them. This permits
ordinary `!Send` locals inside the body, but the stack cannot migrate for load
balancing. Polling and dropping on the wrong thread are rejected by runtime
checks.

Fiber stacks are finite. The default is 1 MiB, and `stack_size` is available
only on fiber specs. Size it for recursion and large stack frames rather than
treating it as a growable task stack.

Messages returned by fiber receive operations own detached storage. Do not
carry a borrowed process-heap term across a suspension; detach it as an
`OwnedTerm` first. The API and lifetimes enforce the common cases. The detailed
rules and the current experimental limitations live in
[Environment and suspension](03-env-and-suspend.md) and the
[`dreamvm-fiber` scope](../crates/dreamvm-fiber.md).

## Supervise bare process homes

`Child::process` accepts a factory because each restart needs a fresh
`ProcessSpec` and a fresh `FnOnce` body. Start the tree through the same `Node`
used for other process operations:

```rust
let child = Child::process(worker_id, move || {
    ProcessSpec::thread(worker_name.clone(), move |mut ctx| {
        ctx.ready();
        run_blocking_worker(&mut ctx)
    })
})
.restart(RestartType::Transient);

let supervisor = node.spawn_supervisor(
    SupervisorSpec::new(RestartStrategy::OneForOne).child(child),
)?;
```

`Node::spawn_supervisor` returns a VM-scoped `ProcessHandle`. Async, thread, and
fiber children use the same `Child::process` constructor; the factory's return
type selects the home. The process-homes example exercises restart, linked
exits, `trap_exit`, and thread admission through this public API.

See [Lifecycle and supervision](05-lifecycle.md) for initialization, exit
reasons, panic handling, and restart policy.

## The VM-internal specialist

DREAM also needs a narrow path for VM adapters whose mailbox work must be
driven directly by the scheduler. Architecture documents call this role the
in-scheduler `NativeProcess` specialist. It is not a public
`dreamvm-native` process home today: the current implementation uses the
internal `RustProcess` and `DriveRustProcess` traits for runtime hosts.

Application services should use `TypedGenServer` or a `ProcessSpec` home. A
public specialist API would need explicit reduction accounting, non-blocking
callbacks, and a concrete use case; it should not become a second gen_server
layer.

## A practical default

- Choose `TypedGenServer` for a long-lived stateful service.
- Choose `async_task` when the library and control flow are async.
- Choose `thread` when the library blocks or requires thread affinity.
- Choose `fiber` when straight-line mailbox code matters and its experimental,
  pinned-stack contract is acceptable.
- Keep short caller-owned operations inline as BIFs.

Measure before moving a hot path between homes. The homes have different
scheduling and message-crossing costs; [Performance](15-performance.md) owns
the measurement guidance rather than this selection guide.
