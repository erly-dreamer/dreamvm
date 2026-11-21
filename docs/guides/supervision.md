# Supervision: let it crash, in Rust

A supervisor is a process whose only job is starting other processes and
deciding what to do when they die. It is the piece that turns "this process
crashed" from an outage into a restart, and DREAM gives native Rust processes
the same one Erlang has, with no BEAM code required.

This guide builds a supervisor with one worker, crashes the worker on purpose,
and watches a replacement take over. The runnable version is the
[native-supervision example](../../examples/native-supervision/).

The examples share this protocol: a `Run` call answered with `Completed`.

```rust
use dreamvm_native::prelude::*;

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(Completed)]
struct Run {
    value: i64,
}

#[derive(Debug, Encode, Decode)]
#[term(tuple)]
struct Completed {
    value: i64,
}
```

## Start a supervisor

Supervisor types live in `dreamvm_native::process` rather than the prelude:

```rust
use dreamvm_native::prelude::*;
use dreamvm_native::process::SupervisorSpec;
use std::time::Duration;

# fn main() -> Result<(), Box<dyn std::error::Error>> {
let vm = Vm::start_blocking(VmConfig::new())?;
let node = vm.node().clone();

let supervisor = node.spawn_supervisor_blocking(
    SupervisorSpec::new()
        .named(atom("job_supervisor"))
        .intensity(3, Duration::from_secs(60)),
)?;
# Ok(()) }
```

`intensity(3, 60s)` is the restart budget: more than three restarts within
sixty seconds and the supervisor gives up, stops its children, and exits.
Without `intensity`, a supervisor allows OTP's default of one restart in five
seconds.

That limit is the point, not a safety valve. Restarting works because it clears
transient bad state; a process that keeps dying is not suffering from transient
bad state, and retrying forever would hide a real failure behind an infinite
loop. Exceeding the intensity hands the problem to whoever supervises the
supervisor.

The default strategy is `SupervisorStrategy::OneForOne`: restart only the
child that failed. `OneForAll` stops every surviving child and restarts them
all, and `RestForOne` restarts the failed child plus every child started after
it. These are OTP's strategies with OTP's semantics. OTP's retired
`simple_one_for_one` is deliberately absent; add and remove children through
the running supervisor handle instead.

`SupervisorSpec::auto_shutdown` and `Child::significant` follow OTP's
`auto_shutdown` rules for children whose exit should stop the supervisor. A
spec OTP's `supervisor` would reject, such as a duplicate child id, a zero
restart period, or a permanent significant child, returns a `SpecError` before
anything starts. `SupervisorSpec::validate` runs the same checks on their own.

## Define a child

A child specification pairs an identifier with a factory closure. The
supervisor calls the factory to start the child and calls it again for every
restart, which is how a restarted process gets clean state.

```rust
# use dreamvm_native::prelude::*;
# #[derive(Encode, Decode, Request)] #[term(tuple)] #[reply(Completed)] struct Run { value: i64 }
# #[derive(Debug, Encode, Decode)] #[term(tuple)] struct Completed { value: i64 }
use dreamvm_native::process::{Child, RestartType, Shutdown};
use std::time::Duration;

# fn main() {
let worker = Child::process(atom("job_worker"), || {
    ProcessSpec::async_task(|mut ctx| async move {
        ctx.ready();
        while let Some(delivery) = ctx.recv::<Run>().await {
            if let Delivery::Call { msg, from } = delivery {
                let _ = ctx.reply(from, Completed { value: msg.value * 2 });

                // Crash on purpose, to watch the restart.
                return Err(FiberExit::stop(atom("simulated_failure")));
            }
        }
        Ok(())
    })
    .registered(atom("job_worker"))
    .init_timeout(Duration::from_secs(1))
})
.restart(RestartType::Transient)
.shutdown(Shutdown::Timeout(Duration::from_secs(5)));
# let _ = worker;
# }
```

The pieces:

- **`Child::process`**: a worker child. The atom is the child's identifier
  within the supervisor, used later to terminate or delete it.
  `Child::service` supervises a `ServiceSpec`, and `Child::supervisor` nests
  another `SupervisorSpec`.
- **`.registered(...)`**: registers the process under a name so callers can
  reach it without holding a pid.
- **`.init_timeout(...)`**: how long the child has to acknowledge
  initialization with `ctx.ready()` or its first receive. A process that hangs
  during start-up fails the start instead of looking healthy.
- **`RestartType::Transient`**: restart after an abnormal exit, leave it dead
  after a normal one. `Permanent`, the default, always restarts; `Temporary`
  never does. These are OTP's restart types.
- **`Shutdown::Timeout(...)`**: how long the child gets to clean up when the
  supervisor stops it, before it is killed. `Shutdown::BrutalKill` kills at
  once, and `Shutdown::Infinity` waits, as OTP does for nested supervisors.
  The supervisor stops a child with the exit signal `shutdown`. As with a
  gen_server, a typed service runs `TypedGenServer::terminate` on that signal
  only when its `TypedGenServer::trap_exit` returns `true`; otherwise the
  signal ends it at once and its state just drops.

## Start it and call it

```rust
# use dreamvm_native::prelude::*;
# use dreamvm_native::process::{Child, RestartType, SupervisorSpec};
# use std::time::Duration;
# #[derive(Encode, Decode, Request)] #[term(tuple)] #[reply(Completed)] struct Run { value: i64 }
# #[derive(Debug, Encode, Decode)] #[term(tuple)] struct Completed { value: i64 }
# fn job_worker() -> Child {
#     Child::process(atom("job_worker"), || {
#         ProcessSpec::async_task(|mut ctx| async move {
#             ctx.ready();
#             while let Some(delivery) = ctx.recv::<Run>().await {
#                 if let Delivery::Call { msg, from } = delivery {
#                     let _ = ctx.reply(from, Completed { value: msg.value * 2 });
#                     return Err(FiberExit::stop(atom("simulated_failure")));
#                 }
#             }
#             Ok(())
#         })
#         .registered(atom("job_worker"))
#         .init_timeout(Duration::from_secs(1))
#     })
#     .restart(RestartType::Transient)
# }
# fn main() -> Result<(), Box<dyn std::error::Error>> {
# let vm = Vm::start_blocking(VmConfig::new())?;
# let node = vm.node().clone();
# let supervisor = node.spawn_supervisor_blocking(SupervisorSpec::new())?;
# let worker = job_worker();
let first_worker = supervisor.start_child_blocking(worker)?;

let first = node.call_blocking(atom("job_worker"), Run { value: 21 }, Duration::from_secs(2))?;
# assert_eq!(first.value, 42);
# let _ = first_worker;
# assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
# Ok(()) }
```

The process starts, registers `job_worker`, and acknowledges that it is ready
before `start_child_blocking` returns. Callers then reach it by name.

## Survive the crash

The body above returns `Err(FiberExit::stop(...))` right after answering its
first call, so the worker dies as soon as it has done one unit of work.

Because the child is `Transient` and the exit was abnormal, the supervisor
calls the factory again. The replacement process gets a new pid, fresh state,
and the same registered name:

```rust
# use dreamvm_native::prelude::*;
# use dreamvm_native::process::{Child, RestartType, SupervisorSpec};
# use std::time::Duration;
# #[derive(Encode, Decode, Request)] #[term(tuple)] #[reply(Completed)] struct Run { value: i64 }
# #[derive(Debug, Encode, Decode)] #[term(tuple)] struct Completed { value: i64 }
# fn job_worker() -> Child {
#     Child::process(atom("job_worker"), || {
#         ProcessSpec::async_task(|mut ctx| async move {
#             ctx.ready();
#             while let Some(delivery) = ctx.recv::<Run>().await {
#                 if let Delivery::Call { msg, from } = delivery {
#                     let _ = ctx.reply(from, Completed { value: msg.value * 2 });
#                     return Err(FiberExit::stop(atom("simulated_failure")));
#                 }
#             }
#             Ok(())
#         })
#         .registered(atom("job_worker"))
#         .init_timeout(Duration::from_secs(1))
#     })
#     .restart(RestartType::Transient)
# }
# fn main() -> Result<(), Box<dyn std::error::Error>> {
# let vm = Vm::start_blocking(VmConfig::new())?;
# let node = vm.node().clone();
# let supervisor = node.spawn_supervisor_blocking(SupervisorSpec::new().child(job_worker()))?;
# let crashed = node.whereis("job_worker").expect("worker registered").pid();
# let first = node.call_blocking(atom("job_worker"), Run { value: 21 }, Duration::from_secs(2))?;
# while node.whereis("job_worker").is_none_or(|h| h.pid() == crashed) {
#     std::thread::sleep(Duration::from_millis(5));
# }
# let _ = supervisor;
// Resolves to the replacement.
let after_restart =
    node.call_blocking(atom("job_worker"), Run { value: 11 }, Duration::from_secs(2))?;
# assert_eq!((first.value, after_restart.value), (42, 22));
# Ok(()) }
```

Nothing changes at the call site. This is the payoff of registering a name:
the node resolves the name on each call, so the caller never learns that the
process it talked to a moment ago no longer exists. A call that arrives while
the replacement is still starting can fail with `CallError::ServerDown`; retry
it, as you would against an Erlang tree.

## Keep resources with the service

`ServiceInitContext::resource_owner()` and `ServiceContext::resource_owner()`
lend the service's owner capability. Pass it to `Resource::new_owned` when
creating a resource during initialization or a callback, so a resource type
that implements `OnOwnerDown` learns when that service exits.

The resource's `OnOwnerDown` hook runs for that service's pid when it exits.
Existing Rust references keep the value alive after that notification; its
destructor runs when the last reference is dropped. A restarted service has a
new pid and a new owner capability, even when callers keep using the same name.

## Pause a raw service for inspection

Raw `gen_server` services, started with `ServiceSpec::gen_server`, answer OTP's
`sys` requests. From another process in the same VM:

```erlang
try
    ok = sys:suspend(ServicePid, 2000),
    sys:get_status(ServicePid, 2000)
after
    sys:resume(ServicePid, 2000)
end.
```

While suspended, ordinary calls, casts, and info messages wait in the service's
mailbox and run in arrival order after `sys:resume`. Typed services do not
answer `sys` requests, so a `sys` call to one waits until its timeout. See the
`dreamvm_native::process::raw` module for the status shape.

## Manage children at runtime

Children can be stopped, restarted, and removed by their identifier:

```rust
# use dreamvm_native::prelude::*;
# use dreamvm_native::process::{Child, RestartType, SupervisorSpec};
# use std::time::Duration;
# #[derive(Encode, Decode, Request)] #[term(tuple)] #[reply(Completed)] struct Run { value: i64 }
# #[derive(Debug, Encode, Decode)] #[term(tuple)] struct Completed { value: i64 }
# fn job_worker() -> Child {
#     Child::process(atom("job_worker"), || {
#         ProcessSpec::async_task(|mut ctx| async move {
#             ctx.ready();
#             while let Some(delivery) = ctx.recv::<Run>().await {
#                 if let Delivery::Call { msg, from } = delivery {
#                     let _ = ctx.reply(from, Completed { value: msg.value * 2 });
#                     return Err(FiberExit::stop(atom("simulated_failure")));
#                 }
#             }
#             Ok(())
#         })
#         .registered(atom("job_worker"))
#         .init_timeout(Duration::from_secs(1))
#     })
#     .restart(RestartType::Transient)
# }
# fn main() -> Result<(), Box<dyn std::error::Error>> {
# let vm = Vm::start_blocking(VmConfig::new())?;
# let supervisor = vm.node().spawn_supervisor_blocking(SupervisorSpec::new().child(job_worker()))?;
// Stop the process and keep its specification for a later restart.
supervisor.terminate_child_blocking(atom("job_worker"))?;
let restarted = supervisor.restart_child_blocking(atom("job_worker"))?;

// Stop it again and drop the specification entirely.
supervisor.terminate_child_blocking(atom("job_worker"))?;
supervisor.delete_child_blocking(atom("job_worker"))?;

let counts = supervisor.count_children_blocking()?;
# let _ = (restarted, counts);
# Ok(()) }
```

These follow OTP's `supervisor:start_child/2`, `terminate_child/2`,
`restart_child/2`, `delete_child/2`, `which_children/1` (`children_blocking`),
and `count_children/1`. Each returns `SupervisorOperationError` with the same
cases OTP reports: `NotFound`, `Running`, `AlreadyPresent`, `AlreadyStarted`
(which carries the running child's process, like OTP's
`{error, {already_started, Pid}}`), and `InvalidChild` for a `significant`
child the supervisor's `auto_shutdown` does not allow. As in OTP,
`children_blocking` lists the most recently started child first.

## Shut down

```rust
# use dreamvm_native::prelude::*;
# fn main() -> Result<(), Box<dyn std::error::Error>> {
# let vm = Vm::start_blocking(VmConfig::new())?;
let shutdown = vm.stop_blocking();
assert_eq!(shutdown, ShutdownOutcome::Drained);
# Ok(()) }
```

Stopping the VM stops supervisors, which stop their children in reverse start
order according to each child's `Shutdown` policy. `Drained` confirms every
process exited on its own rather than being abandoned at a deadline.

## Supervision from BEAM code

A Rust service registered with `register_service!` can be started from an
ordinary Erlang or Elixir supervision tree. `dreamvm:spawn_native(Type,
Arguments, Name)` decodes `Arguments` into the service's init type, starts it
linked to the caller, and returns `{ok, Pid}` once it is initialized, so it
fits an OTP child spec's `start` entry:

```erlang
#{id => counter,
  start => {dreamvm, spawn_native, [counter, {init, 0}, counter]}}
```

From the BEAM side the service is a `gen_server`, started as `proc_lib`
starts one: it shares the caller's group leader and records `'$ancestors'`
and `'$initial_call'`. When it stops with a reason other than `normal`,
`shutdown` or `{shutdown, _}`, the logger receives `proc_lib`'s crash report,
as for a crashed Erlang worker. See [Elixir with Rust](elixir-with-rust.md)
and [Erlang with Rust](erlang-with-rust.md).

## What to read next

- [Errors and process lifecycle](errors-and-lifecycle.md): the exit reasons
  restart policies react to.
- [Native supervision example](../../examples/native-supervision/): this guide
  as a checked program.
