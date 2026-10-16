# Supervision: let it crash, in Rust

A supervisor is a process whose only job is starting other processes and
deciding what to do when they die. It is the piece that turns "this process
crashed" from an outage into a restart, and DREAM gives native Rust processes
the same one Erlang has — no BEAM code required.

This guide builds a supervisor with one worker, crashes the worker on purpose,
and watches a replacement take over. The runnable version is the
[native-supervision example](../../examples/native-supervision/).

## Start a supervisor

Supervisor types live in `dreamvm_native::process` rather than the prelude:

```rust
use dreamvm_native::prelude::*;
use dreamvm_native::process::{Child, RestartType, Shutdown, SupervisorSpec};

let vm = Vm::start_blocking(VmConfig::new())?;
let node = vm.node().clone();

let supervisor = node.spawn_supervisor_blocking(
    SupervisorSpec::new()
        .named(atom("job_supervisor"))
        .intensity(3, Duration::from_secs(60)),
)?;
```

`intensity(3, 60s)` is the restart budget: more than three restarts inside
sixty seconds and the supervisor gives up and terminates itself.

That limit is the point, not a safety valve. Restarting works because it clears
transient bad state; a process that keeps dying is not suffering from transient
bad state, and retrying forever would hide a real failure behind an infinite
loop. Exceeding the intensity escalates the problem to whoever supervises the
supervisor.

The default strategy is `OneForOne`: restart only the child that failed.
`.strategy(SupervisorStrategy::OneForAll)` stops every surviving child and
restarts the whole tree, and `RestForOne` restarts the failed child plus
everything started after it. These are OTP's strategies with OTP's semantics.
OTP's retired `simple_one_for_one` is deliberately absent; add and remove
children through the running supervisor handle instead.

## Define a child

A child specification pairs an identifier with a factory closure. The
supervisor calls the factory to start the child and calls it again for every
restart, which is how a restarted process gets clean state.

```rust
let worker = Child::process(atom("job_worker"), move || {
    ProcessSpec::async_task(move |mut ctx| async move {
        ctx.ready();

        loop {
            match ctx.recv::<Run>().await {
                Some(Delivery::Call { msg, from }) => {
                    let _ = ctx.reply(from, Completed { value: msg.value * 2 });

                    // Crash on purpose, to watch the restart.
                    return Err(ExitReason::stop(atom("simulated_failure")));
                }
                Some(_) => {}
                None => return Ok(()),
            }
        }
    })
    .registered(atom("job_worker"))
    .init_timeout(Duration::from_secs(1))
})
.restart(RestartType::Transient)
.shutdown(Shutdown::Timeout(Duration::from_secs(5)));
```

The pieces:

- **`Child::process`** — a worker child. The atom is the child's identifier
  within the supervisor, used later to terminate or delete it.
- **`.registered(...)`** — registers the process under a name so callers can
  reach it without holding a pid.
- **`.init_timeout(...)`** — how long the child has to call `ctx.ready()`. A
  process that hangs during startup fails the spawn instead of looking healthy.
- **`RestartType::Transient`** — restart on abnormal exit, leave it dead after
  a normal one. `Permanent` always restarts; `Temporary` never does. These are
  the OTP restart types with OTP semantics.
- **`Shutdown::Timeout(...)`** — how long the child gets to clean up when the
  supervisor stops it, before it is killed.

## Start it and call it

```rust
let first_worker = supervisor.start_child_blocking(worker)?;
```

The process starts, registers `job_worker`, and is ready. Callers reach it by
name:

```rust
let first = node.call_blocking(
    atom("job_worker"),
    Run { value: 21 },
    Duration::from_secs(2),
)?;
```

## Survive the crash

The factory above returns `Err(ExitReason::stop(...))` right after answering
its first call, so the worker dies as soon as it has done one unit of work.

Because the child is `Transient` and the exit was abnormal, the supervisor
calls the factory again. The replacement process gets a new pid, fresh state,
and the same registered name.

```rust
// Resolves to the replacement automatically.
let after_restart = node.call_blocking(
    atom("job_worker"),
    Run { value: 11 },
    Duration::from_secs(2),
)?;
```

Nothing changes at the call site. This is the payoff of registering a name:
because the node resolves the name per call, the caller never learns that the
process it talked to a moment ago no longer exists.

## Inspect native child startup

A native child inherits its parent's group leader before its initializer runs.
A hosted service or supervisor also starts with a process dictionary
containing `$ancestors`, headed by the parent's registered name or PID,
followed by the parent's own ancestry. Interpreted calls from the initializer
or service callbacks observe that same dictionary and PID.

For a Rust service, `$initial_call` and `process_info(Pid, initial_call)` identify
`{dreamvm_native, gen_server, 0}`. This tuple describes the native process for
diagnostics; it does not name a callable BEAM export. Initialization completes
when the factory returns its service state. Starting the tree waits for that
acknowledgement, including any BEAM calls awaited by an asynchronous factory.

## Keep resources with the service

`ServiceInitContext::resource_owner()` and `ServiceContext::resource_owner()`
borrow the original service's revocable capability. Use it when creating a
resource during initialization or a callback:

```rust
let resource = Resource::new_owned(policy_file, ctx.resource_owner())?;
```

The resource receives `OnOwnerDown` for that service's PID when it exits.
Existing Rust references can keep the resource value alive after notification;
its destructor runs when the last reference is dropped. A restarted service
has a new PID and capability, even when callers continue using the same name.

An applied BEAM function and its linked Rust callbacks execute under the
original service's PID and dictionary. A caught error can become a reply;
an error propagated out of the service's apply terminates that service with
its ordinary reason. The supervisor then applies its configured restart rule.
The replacement initializes afresh before the registered service is ready.

An uncaught BEAM exception also reaches the configured OTP logger as a
structured crash event. A logger handler can match its original identity and diagnostic
fields:

```erlang
#{meta := #{pid := Pid, gl := GroupLeader},
  msg := {report, #{label := {proc_lib, crash}, report := [Info, _]}}} = Event,
{error_info, {Class, Reason, Stacktrace}} = lists:keyfind(error_info, 1, Info).
```

The native report includes `pid`, `error_info`, `ancestors`, and a valid
`initial_call` from the dying process dictionary. It retains the original
BEAM stack through nested linked Rust callbacks. The neighbour list contains
`{neighbour, Fields}` reports for nontrapping linked local processes, including
processes on other scheduler homes. Connected visible foreign neighbours use
ordinary RPC under the dying process's PID. Collection follows proc_lib's bound
of fifteen neighbours and omits hidden, disconnected or unavailable targets.
RPC uses its ordinary infinite timeout; killing the process or closing the VM
still retires the diagnostic without waiting for a remote reply. OTP's logger
continues to own filtering, handler dispatch and formatting, and the supervisor
publishes its ordinary child-termination report separately.

An uncaught apply action propagates its BEAM child's exception to the original
service root. For a `throw(Reason)`, the report retains
`{throw, Reason, Stacktrace}`, while monitors observe
`{{nocatch, Reason}, Stacktrace}`. Use a caught action to handle that exception
and continue. This differs from throwing a value inside an Erlang
`gen_server` callback, where OTP treats the throw as a callback return.

`exit(normal)`, `exit(shutdown)` and `exit({shutdown, Detail})` omit this
crash event. Their original monitor/link reasons and the supervisor's restart
policy still apply. An external kill follows the signal terminal path rather
than entering this exception-report producer.

An OTP application that owns the supervisor also owns these Rust children.
Stopping the application shuts down its services and retires their state
through the existing service termination hooks.

## Pause a hosted service for inspection

Typed and raw services started through `ServiceSpec` accept `sys:suspend/2`,
`sys:resume/2` and `sys:get_status/2`. From another process in the same VM:

```erlang
try
    ok = sys:suspend(ServicePid, 2000),
    sys:get_status(ServicePid, 2000)
after
    sys:resume(ServicePid, 2000)
end.
```

The suspend acknowledgement marks a serialized callback boundary. An active
callback or applied BEAM child finishes first; a deferred reply does not block
that boundary. While suspended, ordinary calls, casts and info messages remain
in the service's original mailbox. System requests and process termination
still work. Resume continues with the same PID and state, and repeated suspend
or resume requests are safe.

A system-request timeout does not cancel a command already sent. Keep the
service PID and arrange to resume it even if inspection fails. See
[Observing native processes](../reference/rust-sdk/observability.md#pause-and-inspect-a-hosted-service)
for the status shape and raw custom-hook behavior.

## Manage children at runtime

Children can be stopped and removed by their identifier:

```rust
// Stop the process, keep its specification for a later restart.
supervisor.terminate_child_blocking(atom("job_worker"))?;

// Drop the specification entirely.
supervisor.delete_child_blocking(atom("job_worker"))?;
```

## Shut down

```rust
let shutdown = vm.stop_blocking();
assert!(matches!(shutdown, ShutdownOutcome::Drained));
```

Stopping the VM stops supervisors, which stop their children in reverse start
order according to each child's `Shutdown` policy. `Drained` confirms every
process exited on its own rather than being abandoned at a deadline.

## Supervision from BEAM code

A Rust service linked into a DREAM executable can equally be started from an
ordinary Erlang or Elixir supervision tree — it is a `gen_server` from the BEAM
side, so it goes in a child spec like any other. See
[Elixir with Rust](elixir-with-rust.md) and
[Erlang with Rust](erlang-with-rust.md).

## What to read next

- [Errors and process lifecycle](errors-and-lifecycle.md) — the exit reasons
  restart policies react to.
- [Native supervision example](../../examples/native-supervision/) — this guide
  as a checked program.
