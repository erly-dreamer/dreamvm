# Errors and process lifecycle

DREAM isolates failures per actor in the same way Erlang and Elixir do: an
unhandled failure terminates one actor rather than corrupting shared memory or
aborting the OS process, while links, monitors, and supervisors decide how the
rest of the system responds.

## Rust panics are contained per process

In standard Rust, an uncaught panic inside a thread or task either aborts the
binary or leaves shared `Mutex` guards poisoned. Inside a DREAM actor (whether
it runs in `TypedGenServer`, `Async`, `Thread`, or `Fiber`), DREAM catches
unwinding panics (`panic = "unwind"`) and terminates only that actor with exit
reason `{rust_panic, Message}`.

Linked actors, monitors, and supervisors observe `{rust_panic, Message}` as an
ordinary abnormal exit. A supervisor restarts a fresh actor instance from its
factory closure while its restart policy and intensity budget allow; every
unrelated actor continues running.

## Normal and abnormal exits (`ProcessExit`)

Every `ProcessSpec` body (`async_task`, `thread`, and `fiber`) returns
`Result<(), ProcessExit>`:

- `Ok(())` exits with reason `normal`.
- `Err(ProcessExit::stop(reason))` exits with the atom reason you supply. A
  reason other than `normal` or `shutdown` is abnormal: it triggers linked
  exits and `Transient` supervisor restarts.
- `Err(ProcessExit::shutdown())` exits with `shutdown` (and
  `Err(ProcessExit::shutdown_with(detail))` exits with `{shutdown, detail}`),
  which supervisors treat as an intentional stop rather than a crash.

```rust,no_run
use dreamvm::prelude::*;

fn build_worker(connection_lost: bool) -> dreamvm::process::ThreadProcessSpec {
    ProcessSpec::thread(move |mut ctx| {
        ctx.ready();

        if connection_lost {
            return Err(ProcessExit::stop(atom("connection_lost")));
        }

        Ok(())
    })
}
```

When a service needs an arbitrary structured term as its exit reason, return a
stop action with an `OwnedTerm` from `TypedGenServer`.

### Initialization readiness (`ctx.ready()`)

Calling `ctx.ready()` (or entering the first receive, or returning `Ok(())`)
completes process startup so the caller's `spawn_process` or supervisor start
call can return; in `Async` and `Fiber` bodies, the first sleep
(`AsyncCtx::sleep` or `Fiber::sleep`) also acknowledges it. The
[lifecycle reference](../reference/rust-sdk/lifecycle.md) documents further
acknowledgements. Startup failures before readiness report distinct
`SpawnError` variants:

- Returning an error or panicking inside a `ProcessSpec` body before
  `ctx.ready()` (or returning `Err` from a service initializer) fails the spawn
  with `SpawnError::InitFailed { reason }` (with `reason` set to `rust_panic`
  when a `ProcessSpec` body unwinds before readiness).
- Panicking inside a synchronous `ServiceSpec` initializer or supervised child
  factory closure before the process starts fails with
  `SpawnError::FactoryPanicked { message }`.
- Exceeding `ProcessSpec::init_timeout` (for receive-loop processes) or the
  deadline passed to `ServiceSpec::builder_async(init).init_timeout(timeout)` (plain
  `ServiceSpec::typed_async` has no default timeout) before signaling readiness
  fails with `SpawnError::InitTimeout { timeout }`. The async deadline covers
  the initializer call itself as well as the future it returns.
- A process that ends without ever reporting readiness, for example because it
  was killed before its body ran, fails with `SpawnError::InitFailed` whose
  `reason` is `noproc`.

A start that fails is killed. Its pid and registered name are released once its
scheduler retires it, which can follow the error by a moment; if it is still
running when the spawn returns, stopping the VM retires it.

## Links: failing together

A link is bidirectional: if either linked actor exits with an abnormal reason,
the peer receives the same exit signal and terminates too unless it traps exits.
Normal (`normal`) exits never terminate a linked peer; a peer that traps exits
receives the `normal` exit as a message.

```rust
# use dreamvm::prelude::*;
# use dreamvm::process::AsyncCtx;
# fn example(ctx: &AsyncCtx, worker_pid: &Pid) -> Result<(), Box<dyn std::error::Error>> {
ctx.link(worker_pid)?;
# Ok(())
# }
```

Use links when two actors belong to one unit of work (such as a session and its
dedicated reader) so neither outlives the other on failure.

## Monitors: observing exits without crashing

A monitor is one-way: watching another actor never kills the watcher. When the
target exits (or if it is already dead when monitored), DREAM delivers a
`Delivery::Down` message carrying the monitor `Ref`, the `DownObject`, and the
exit reason:

```rust
# use dreamvm::prelude::*;
# use dreamvm::process::AsyncCtx;
# fn example(ctx: &AsyncCtx, worker_pid: &Pid) -> Result<(), Box<dyn std::error::Error>> {
let monitor = ctx.monitor(worker_pid)?;
let _expected_ref = monitor.reference();
# Ok(())
# }
```

From host code outside an actor, `handle.wait().await` (or `wait_blocking()`)
monitors the process and returns its `OwnedTerm` exit reason (`noproc` if it had
already exited).

## Trapping exits

Enabling `.trap_exit(true)` converts incoming link exit signals, including
`normal`, into `Delivery::Exit { pid, reason_atom, reason }` mailbox messages
so coordinators and resource managers can clean up and continue:

```rust
# use dreamvm::prelude::*;
let coordinator = ProcessSpec::async_task(|mut ctx| async move {
    while let Some(delivery) = ctx.recv::<String>().await {
        if let Delivery::Exit { pid, reason, .. } = delivery {
            eprintln!("linked peer {pid} exited with {reason:?}");
        }
    }
    Ok(())
})
.trap_exit(true);
# let _ = coordinator;
```

Unconditional `kill` signals (`exit(Pid, kill)`) bypass `trap_exit` and
terminate the target with reason `killed`, matching OTP.

For most worker pools and services, declare a `SupervisorSpec` rather than
hand-rolling link and restart loops; see [Supervision](supervision.md).

## Graceful VM shutdown (`Vm::stop`)

`vm.stop_blocking()` shuts down supervisors in reverse start order according to
each child's `Shutdown` policy and returns a `ShutdownOutcome`; the async
`vm.stop().await` returns the same outcome as
`Result<ShutdownOutcome, ShutdownError>`:

```rust
# use dreamvm::prelude::*;
# fn example(vm: Vm) {
match vm.stop_blocking() {
    ShutdownOutcome::Drained => println!("all supervised children retired cleanly"),
    ShutdownOutcome::TimedOut => eprintln!("shutdown deadline elapsed before all actors exited"),
    ShutdownOutcome::Halted { status } => eprintln!("VM halted with status {status}"),
}
# }
```

`Halted { status }` covers both paths: a direct `erlang:halt/1` stops at
once, while `init:stop/1` shuts the booted kernel down first and then halts
with the requested status.

Log or return an error whenever shutdown reports `TimedOut` or `Halted` rather
than `Drained`. Dropping `Vm` without calling `stop` tears the VM down
immediately without running orderly child shutdown hooks.

## When to return `Result` versus crashing

Return a typed `Result` for expected domain outcomes that the caller knows how
to handle (invalid user input, insufficient quota, or a missing record), and let
the actor exit abnormally when internal state invariants break so its supervisor
can restart a clean replacement. For the full mental model behind process
isolation and supervision, see [The process model](../concepts/process-model.md).

## What to read next

- [Supervision](supervision.md) and
  [`02-rust-supervised-workers`](../../examples/02-rust-supervised-workers/):
  restart policies, intensity budgets, and registered-name recovery.
- [Lifecycle and cancellation contract](../reference/rust-sdk/lifecycle.md):
  exact error enums, `BirthMonitorReceipt`, and async cancellation rules.
- [Messaging](messaging.md): matching `Delivery::Down` and `Delivery::Exit` in
  receive loops.
