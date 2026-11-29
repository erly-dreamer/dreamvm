# Supervision: automatic recovery in Rust

A supervisor is an actor whose sole responsibility is starting child processes
and restarting them from clean initial state when they fail. DREAM provides
OTP-style supervision trees (`SupervisorSpec` and `Child`, both included in
`dreamvm::prelude::*`) for pure-Rust actors as well as mixed Rust and BEAM
applications.

For a complete multi-file project demonstrating crash recovery behind a
registered name, `ProcessSummary` inspection, and dynamic child management, see
[`examples/02-rust-supervised-workers/`](../../examples/02-rust-supervised-workers/).

## Start a supervisor

`SupervisorSpec` configures the restart strategy and bounded restart rate
(`intensity`):

```rust,no_run
use dreamvm::prelude::*;
use std::time::Duration;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start_blocking(VmConfig::new())?;
    let node = vm.node();

    let supervisor = node.spawn_supervisor_blocking(
        SupervisorSpec::new()
            .named(atom("webhook_supervisor"))
            .intensity(3, Duration::from_secs(60)),
    )?;
    let _ = supervisor;
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

- **Restart intensity (`intensity(3, 60s)`):** allows up to 3 transient crashes
  within 60 seconds so brief upstream glitches heal automatically, while
  escalating and shutting down the subtree if a persistent bug causes a tight
  crash loop (default: 1 restart per 5 seconds).
- **Strategies (`SupervisorStrategy`):** `OneForOne` (default) restarts only the
  crashed child; `OneForAll` restarts all children together; `RestForOne`
  restarts the crashed child and any children started after it.
- **Validation:** `SupervisorSpec::validate` (also run automatically on spawn)
  rejects invalid trees such as duplicate child IDs or zero-duration windows
  with `SpecError` before starting any child.

## Supervise a `TypedGenServer` with `Child::service`

A supervisor requires a repeatable factory rather than a single preconstructed
value so every restart begins with fresh state. Wrap `ServiceSpec::typed` in
`Child::service`:

```rust,no_run
use dreamvm::prelude::*;
use dreamvm::process::{RestartType, Shutdown};
use std::time::Duration;

struct WebhookWorker {
    delivered: u64,
}

impl TypedGenServer for WebhookWorker {
    type Calls = NoMessage;
    type Cast = NoMessage;
    type Info = NoMessage;
}

fn build_tree() -> SupervisorSpec {
    let worker = Child::service(
        // Child ID inside the supervisor (used by terminate_child / delete_child):
        atom("primary_webhook_worker"),
        // Process registration name used by callers:
        ServiceSpec::typed(|| WebhookWorker { delivered: 0 })
            .registered(atom("webhook_worker")),
    )
    .restart(RestartType::Transient)
    .shutdown(Shutdown::Timeout(Duration::from_secs(5)));

    SupervisorSpec::new()
        .named(atom("webhook_supervisor"))
        .intensity(3, Duration::from_secs(60))
        .child(worker)
}
```

Keep factory closures fast and non-blocking because they run on a scheduler
thread during startup and restarts; use `ServiceSpec::typed_async` when
initialization awaits async setup, or `ServiceSpec::hibernating_typed` (and
`ServiceSpec::hibernating_gen_server` for `raw::GenServer`) when idle workers
should compact into a dormant state.

Note on `Shutdown::Timeout`: when stopping a `TypedGenServer`, DREAM invokes
`TypedGenServer::terminate` on the `shutdown` exit signal when
`TypedGenServer::trap_exit` returns `true`; otherwise the service stops
immediately and drops its state struct.

## Supervise a receive-loop worker with `Child::process`

For `ProcessSpec` homes (`async_task`, `thread`, or `fiber`), `Child::process`
takes a closure returning a fresh `ProcessSpec` on each start and restart:

```rust,no_run
use dreamvm::prelude::*;
use dreamvm::process::{RestartType, Shutdown};
use std::time::Duration;

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(u64)]
struct DeliverBatch {
    count: u64,
    corrupt: bool,
}

fn webhook_child() -> Child {
    Child::process(atom("webhook_worker"), || {
        ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            while let Some(delivery) = ctx.recv::<DeliverBatch>().await {
                if let Delivery::Call { msg, from } = delivery {
                    if msg.corrupt {
                        return Err(ProcessExit::stop(atom("corrupt_payload")));
                    }
                    let _ = ctx.reply(from, msg.count);
                }
            }
            Ok(())
        })
        .registered(atom("webhook_worker"))
        .init_timeout(Duration::from_secs(1))
    })
    .restart(RestartType::Transient)
    .shutdown(Shutdown::Timeout(Duration::from_secs(5)))
}
```

Key child options:

- **`RestartType`:** `Permanent` (default) restarts on any exit; `Transient`
  leaves atom `normal` (`Ok(())`) and atom `shutdown` exits stopped and restarts
  abnormal exits such as `ProcessExit::stop` or panics (note that Rust
  `SupervisorSpec` currently also restarts on tuple `{shutdown, Detail}` exit
  reasons, whereas Erlang's `supervisor` treats `{shutdown, Detail}` as a normal
  stop); `Temporary` never restarts.
- **`Shutdown`:** `Timeout(duration)` gives the child a grace period before
  killing it; `BrutalKill` kills immediately; `Infinity` waits without a cap
  (standard for nested `Child::supervisor` subtrees).
- **`.init_timeout(...)`:** bounds how long the child may take to reach
  `ctx.ready()` or its first `recv`.

## Survive crashes behind a registered name

Addressing a worker by `atom("webhook_worker")` through `Node::call` insulates
callers from individual process crashes. When a corrupt payload triggers
`Err(ProcessExit::stop(...))`, that in-flight call returns `CallError::ServerDown`,
the supervisor spawns a new worker PID under `"webhook_worker"`, and subsequent
calls route to the fresh replacement automatically:

```rust,no_run
# use dreamvm::prelude::*;
# use std::time::Duration;
# #[derive(Encode, Decode, Request)] #[term(tuple)] #[reply(u64)]
# struct DeliverBatch { count: u64, corrupt: bool }
fn send_after_recovery(node: &Node) -> Result<u64, Box<dyn std::error::Error>> {
    let delivered = node.call_blocking(
        atom("webhook_worker"),
        DeliverBatch { count: 10, corrupt: false },
        Duration::from_secs(2),
    )?;
    Ok(delivered)
}
```

## Add, restart, and remove children at runtime

`SupervisorHandle` manages dynamic children while the tree is running, matching
OTP's `supervisor` operations (`start_child`, `terminate_child`,
`restart_child`, `delete_child`, `children`, and `count_children`):

```rust
use dreamvm::prelude::*;
use dreamvm::process::{AsyncProcessSpec, SupervisorHandle};

fn tenant_worker() -> AsyncProcessSpec {
    ProcessSpec::async_task(|mut ctx| async move {
        ctx.ready();
        // Stay alive waiting for messages until terminated by the supervisor.
        while ctx.recv::<NoMessage>().await.is_some() {}
        Ok(())
    })
}

async fn manage_dynamic_worker(
    supervisor: &SupervisorHandle,
) -> Result<(), Box<dyn std::error::Error>> {
    let id = atom("tenant_burst_worker");
    let first = supervisor
        .start_child(Child::process(id.clone(), tenant_worker))
        .await?;

    let active = supervisor.children().await?;
    let counts = supervisor.count_children().await?;
    assert_eq!(counts.active, 1);

    supervisor.terminate_child(id.clone()).await?;
    let restarted = supervisor.restart_child(id.clone()).await?;
    assert_ne!(first.pid(), restarted.pid());

    supervisor.terminate_child(id.clone()).await?;
    supervisor.delete_child(id).await?;
    assert_eq!(supervisor.count_children().await?.specs, 0);
    let _ = active;
    Ok(())
}
# #[tokio::main]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
#     let vm = Vm::start(VmConfig::new()).await?;
#     let supervisor = vm.node().spawn_supervisor(SupervisorSpec::new()).await?;
#     manage_dynamic_worker(&supervisor).await?;
#     assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
#     Ok(())
# }
```

Every method above also provides a `_blocking` counterpart.

To wait for a crashed child's replacement before calling it again, pass the
crashed pid to `wait_for_restart` (or `wait_for_restart_blocking`) with a
timeout. It returns the new instance once that instance has finished starting,
`SupervisorOperationError::TimedOut` if none runs before the deadline, and
`SupervisorStopped` if the supervisor gave up because its restart intensity ran
out. The returned process was alive when the wait returned; like any process,
it can exit afterwards. `SupervisorHandle::is_alive` turns `false` as soon as
operations start failing with `SupervisorStopped`.

## Tie shared resources to a service's lifecycle

`ServiceInitContext::resource_owner()` and `ServiceContext::resource_owner()`
provide a `ResourceOwner` token for `Resource::new_owned`. When that service
exits, DREAM runs the resource's `OnOwnerDown` hook with the exiting `Pid`,
while existing `Resource<T>` handles keep the underlying Rust allocation safe
until the last reference drops.

## Supervise Rust services from OTP (`Erlang`, `Elixir`, and `Gleam`)

When an Erlang, Elixir, or Gleam application owns the root supervision tree,
register your Rust factory with `dreamvm::register_service!` and start it in an
OTP child spec via `dreamvm_native:spawn_link/2,3` (or Elixir
`DreamVM.Native.spawn_link/2,3`):

```erlang
#{
    id => webhook_worker,
    start => {dreamvm_native, spawn_link, [webhook_worker, {init, 0}, webhook_worker]}
}
```

The spawned Rust service links to the OTP supervisor, records `'$ancestors'` and
`'$initial_call'`, and emits standard `proc_lib` crash reports on abnormal
exits. See [Elixir with Rust](elixir-with-rust.md),
[Erlang with Rust](erlang-with-rust.md), and
[Gleam with Rust](gleam-with-rust.md).

## What to read next

- [`02-rust-supervised-workers`](../../examples/02-rust-supervised-workers/):
  runnable webhook supervisor and crash-recovery walkthrough.
- [Errors and process lifecycle](errors-and-lifecycle.md): `ProcessExit`, links,
  monitors, and `ShutdownOutcome`.
- [Observability](observability.md): inspecting live supervised actors with
  `ProcessHandle::summary`, `#[derive(Inspect)]`, and `dreamvm top`.
