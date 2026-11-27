# Failures, exits, and cancellation

Rust errors, BEAM exceptions, and process exits are different signals. Keep
recoverable protocol outcomes in the protocol, return Rust errors to Rust
callers, and use an exit when the process should stop and let its supervisor
decide what happens next.

This page covers the boundaries exposed by `dreamvm`. For process-home
selection, see [Where Rust code runs](process-homes.md).

## What crosses each boundary

| Boundary | Success | Failure seen by the caller |
| --- | --- | --- |
| `Vm::start` | Running `Vm` | `BootError` |
| `Vm::stop` | `ShutdownOutcome`: `Drained`, `TimedOut`, or `Halted { status }` | `ShutdownError` if the async host task is cancelled or panics |
| `Node::intern_atom` | `Atom` | `AtomInternError` |
| `Node::make_ref` | `Ref` minted by that VM | `ReferenceMintError::VmStopped` |
| `Node::send`, `Node::cast` | Message queued | `SendError` |
| `OwnedTerm::decode` | Rust value | `DecodeError` |
| Native BIF | BEAM term | BEAM exception in the calling process |
| `Node::eval`, `Node::eval_mfa` | Decoded Rust value | `EvalError` |
| `Node::compile_and_load` | Loaded module name | `CompileError` |
| Typed BEAM import | Declared Rust return type | `ImportError` |
| `Node::call` | `Request::Reply` | `CallError` |
| `Node::multi_call` | One `MultiCallOutcome` per destination, in order | A `CallError` inside each failed outcome |
| `ProcessHandle::wait` and its variants | Exit reason as an `OwnedTerm` | `WaitError` |
| `Node::spawn_process`, `spawn_service` | `ProcessHandle` | `SpawnError` |
| Process body | `Ok(())` exits `normal` | `Err(ProcessExit)` exits with its reason |
| `Node::spawn_supervisor` | `SupervisorHandle` | `SpecError` |

Match the error enum instead of parsing its `Display` text. Every error type
here implements `std::error::Error`, and variants that wrap another error expose
it through `source()`.

## Decode errors

A value that does not have the shape its Rust type expects fails with
`DecodeError`. At call and eval boundaries the failed term is kept beside the
error, so an application can inspect it or try another type without running
BEAM code again:

- `CallError::Decode { source, error }` and `EvalError::Decode { source, error }`
  keep the reply in `source`.
- `CallError::DecodeRejected { source, error }` reports a reply with the right
  shape whose part could not be projected, such as a resource of the wrong
  type.
- `ImportError::Decode(error)` reports a typed import whose return value did
  not decode.

A typed gen_server answers only the requests its `calls![...]` list names. A
`$gen_call` that matches none of them stops the service with
`{bad_call, Request}`, as an OTP `gen_server` without a matching `handle_call`
clause crashes. `terminate` runs with that reason, and the caller's monitor
reports it as `CallError::ServerDown`. A cast whose payload does not decode as
the service's `Cast` type is offered to `handle_info` as the whole
`{'$gen_cast', Msg}` term; a message that decodes as neither is dropped.

## BEAM exceptions in Rust

`Node::eval` runs an exported function in a fresh BEAM process. If that code
raises, the result is `EvalError::Raised` with the exception class and the
exact reason term:

```rust
# use dreamvm::prelude::*;
# use dreamvm::process::EvalError;
# use std::time::Duration;
# async fn example(node: &Node) {
let result: Result<i64, EvalError> = node
    .eval("billing", "total", vec![42_i64], Duration::from_secs(2))
    .await;

match result {
    Ok(total) => println!("total {total}"),
    Err(EvalError::Raised { class, reason }) => {
        eprintln!("billing:total raised {}: {reason:?}", class.as_str());
    }
    Err(other) => eprintln!("eval failed: {other}"),
}
# }
```

`ExceptionClass` is `Error`, `Exit`, or `Throw`. The reason stays an
`OwnedTerm` rather than being flattened into a string; decode it into a Rust
type when the application knows its shape. A function that is not exported
returns `EvalError::Undef`, and a VM without BEAM execution returns
`EvalError::Unavailable`.

Typed imports report a raised exception as `ImportError::Raised(BeamException)`,
whose `class` and `reason` describe it. They also distinguish `Undef`,
`Timeout`, `Unavailable`, and return-value decode failure. See
[Calling BEAM from Rust](imports.md).

An ordinary tagged return such as `{:error, :not_found}` is not an exception.
Model it as a decodable Rust enum; exceptions are for code that actually
raises.

## Calls are message protocols

`Node::call` sends a `$gen_call` message, monitors the server, and waits for a
typed reply:

- an absent pid or name returns `CallError::ServerDown` with reason `noproc`;
- a server that exits before replying returns `CallError::ServerDown` with its
  exact exit reason;
- a call that reaches no reply in time returns `CallError::Timeout`, and DREAM
  retires the reply alias and the monitor; and
- a process calling itself returns `CallError::CallingSelf`.

A `global` or `via` destination resolves through the registry's
`whereis_name/1` inside the same deadline. A registry that fails returns
`CallError::Resolve(ResolveError::Eval { .. })`, and one that answers with
something other than a pid returns `ResolveError::NotPid`, keeping the
returned term. A process handle from another VM returns
`CallError::Destination(NodeDestError::ForeignProcessHandle { .. })`.

`Node::multi_call` sends one request to several destinations under one shared
deadline and returns one outcome per input, in the same order:

```rust
# use dreamvm::prelude::*;
# use std::time::Duration;
# #[derive(Clone, Encode, Decode, Request)]
# #[term(tuple)]
# #[reply(u64)]
# struct Ping { sequence: u64 }
# async fn example(node: &Node, workers: Vec<ProcessHandle>) {
for outcome in node.multi_call(workers, Ping { sequence: 1 }, Duration::from_secs(2)).await {
    let (destination, result) = outcome.into_parts();
    match result {
        Ok(reply) => println!("{destination:?} replied {reply}"),
        Err(error) => eprintln!("{destination:?} failed: {error}"),
    }
}
# }
```

Each destination accepts anything `IntoNodeDest` does, and a failure affects
only its own outcome. Unlike `gen_server:multi_call/4`, which takes one name on
many nodes, every destination here is independent. Each destination's call
waits on its own OS thread, so keep the list to the size a call fan-out
warrants.

Server exit is a lifecycle outcome, not a `BeamException`: exceptions describe
BEAM code that raised inside an eval or import.

Sending does not tell you the destination is alive. A send to a dead pid
succeeds and the message is dropped, as on the BEAM; a send to a name with no
registered process fails with `SendError::NotRegistered`. Use a monitor or a
call when the application needs a lifecycle result.

## Waiting for a process to exit

`ProcessHandle::wait` registers a monitor and returns the exit reason as an
`OwnedTerm`:

```rust
# use dreamvm::prelude::*;
# async fn example(worker: &ProcessHandle) -> Result<(), Box<dyn std::error::Error>> {
let reason = worker.wait().await?;
match reason.as_atom() {
    Some(atom) if atom.as_str() == "normal" => {}
    _ => eprintln!("worker exited with {reason:?}"),
}
# Ok(())
# }
```

The handle is a cloneable address in one VM. It does not own the process and
keeps nothing after the exit. If the process is already gone when the monitor
is registered, the reason is `noproc`. If the child may exit in microseconds before a separate `wait` call can attach a
monitor, spawn and monitor atomically with `Node::spawn_monitored` or
`Node::spawn_service_monitored`. The returned `BirthMonitorReceipt` registers
the monitor before the child's first turn runs, so `receipt.wait().await`
always observes the child's real exit reason rather than `noproc`. Dropping
`BirthMonitorReceipt` without awaiting demonitors cleanly and leaves the child
running:

```rust
# use dreamvm::prelude::*;
# async fn example(node: &Node) -> Result<(), Box<dyn std::error::Error>> {
let (_child, receipt) = node
    .spawn_monitored(ProcessSpec::async_task(|mut ctx| async move {
        ctx.ready();
        Err(ProcessExit::stop("done"))
    }))
    .await?;
let reason = receipt.wait().await?;
assert_eq!(reason.as_atom(), Some(atom("done")));
# Ok(())
# }
```

Use `wait_timeout` when the caller needs a deadline:

```rust
# use dreamvm::prelude::*;
# use std::time::Duration;
# async fn example(worker: &ProcessHandle) -> Result<(), Box<dyn std::error::Error>> {
let reason = worker.wait_timeout(Duration::from_secs(5)).await?;
# let _ = reason;
# Ok(())
# }
```

Reaching the deadline unregisters the monitor and returns `WaitError::Timeout`;
the process keeps running. The async forms wait on Tokio's blocking pool, so
dropping the future does not end the wait: it continues until the process
exits or the timeout passes. Prefer `wait_timeout` when a caller may give up.
`wait_blocking` and `wait_timeout_blocking` are the ordinary-thread forms.
`WaitError::VmStopped` means the VM closed before it could deliver a reason,
while `WaitError::WorkerSpawn` and `WaitError::WorkerPanicked` report host
wait-worker startup or completion failures separately from VM shutdown.

## Returning from native code

### Native BIFs

A native BIF returns a value or raises a BEAM exception in the calling
process. It must not block the scheduler thread; [Environment and
suspension](env-and-suspend.md) covers work that has to wait.

### Process homes

Async, thread, and fiber bodies return `Result<(), ProcessExit>`:

```rust
# use dreamvm::prelude::*;
# fn connect() -> Result<(), std::io::Error> { Ok(()) }
let worker = ProcessSpec::thread(|mut ctx| {
    ctx.ready();
    connect().map_err(|_| ProcessExit::stop("connection_lost"))?;
    Ok(())
})
.registered(atom("worker"));
# let _ = worker;
```

`Ok(())` exits with reason `normal`. `ProcessExit::stop(reason)` exits with an
abnormal atom reason, `ProcessExit::shutdown("")` with `shutdown`, and
`ProcessExit::normal()` with `normal`. A body's exit reason is always an atom;
an `OwnedTerm` reason that is not an atom becomes `stopped`. Use a typed
service's stop action when the reason must be an arbitrary term.

Initialization has its own result. A process acknowledges startup when it
calls `ready()`, first receives or sleeps, or returns. The spawn call waits
for that acknowledgement:

- an `Err` before it returns `SpawnError::InitFailed { reason }`;
- a panic before it returns `SpawnError::InitFailed` with reason `rust_panic`;
- no acknowledgement within `ProcessSpec::init_timeout` (five seconds by
  default) kills the process and returns `SpawnError::InitTimeout`; and
- a VM that stops first returns `SpawnError::VmStopped`.

After acknowledgement, a failure is an ordinary process exit that links,
monitors, and supervisors observe.

### Typed services

A `TypedGenServer` answers a call with `TypedCallReply` and a cast or info
message with `TypedAction`:

| Value | OTP return shape |
| --- | --- |
| `TypedCallReply::Reply(value)` | `{reply, Reply, State}` |
| `TypedCallReply::ReplyHibernate(value)` | `{reply, Reply, State, hibernate}` |
| `TypedCallReply::ReplyTimeout { reply, after }` | `{reply, Reply, State, Timeout}` |
| `TypedCallReply::NoReply` | `{noreply, State}`; reply later through the `ReplyTo` |
| `TypedCallReply::NoReplyTimeout { after }` | `{noreply, State, Timeout}` |
| `TypedCallReply::stop(reply, reason)` | `{stop, Reason, Reply, State}` |
| `TypedCallReply::stop_noreply(reason)` | `{stop, Reason, State}` |
| `TypedAction::Continue` | `{noreply, State}` |
| `TypedAction::Hibernate` | `{noreply, State, hibernate}` |
| `TypedAction::Timeout { after }` | `{noreply, State, Timeout}` |
| `TypedAction::stop(reason)` | `{stop, Reason, State}` |

A receive timeout calls `TypedGenServer::handle_timeout`, the typed form of
`handle_info(timeout, State)`, when no message arrives within `after`. Any
message cancels it, and `Duration::ZERO` fires only if the mailbox is empty.

A stop reason is an `OwnedTerm`, an `Atom`, or text naming an atom. It is passed
to `terminate` and becomes the process exit reason. A stop with a reply runs
`terminate` first, then delivers the reply, then exits, as OTP's `gen_server`
does: anything `terminate` sends reaches the caller before the reply. A stop without a reply leaves
the caller waiting only until its monitor reports `ServerDown(reason)`.

To answer later, return `TypedCallReply::NoReply`, take the capability with
`ServiceContext::take_reply_to`, and answer from detached work with
`Node::reply`. That work is outside the service's failure boundary: a panic
there sends no reply and does not stop the service. Represent expected
failures in the request's reply type.

`ServiceSpec::typed`, `typed_with_init`, and `typed_async` constructors may
return the service or `Result<Service, E>`. An `Err` returns
`SpawnError::InitFailed { reason }` with `E` encoded as the exact reason term; an
`E` that cannot be encoded reports `badarg`. A constructor that panics returns
`SpawnError::FactoryPanicked { message }`. `typed_async` runs its initializer
off the scheduler and waits without a deadline;
`typed_async_with_init_timeout` returns `SpawnError::InitTimeout` and releases
the provisional process and its name when the deadline passes.

A service with reconstructible caches or buffers can implement
`TypedHibernate` and start through `ServiceSpec::hibernating_typed`, or
`Node::spawn_hibernating_service_once` for a value started once. The service
hibernates on `ReplyHibernate`, `TypedAction::Hibernate`, or after a
`HibernateAfter::After(duration)` idle period, and resumes before its next
message. A failed `TypedHibernate::resume` exits the service with its reason.
Raw services use the parallel `raw::Hibernate` trait with
`ServiceSpec::hibernating_gen_server`.

## Links, monitors, and supervisors

An abnormal exit after startup follows the ordinary BEAM rules:

- A linked process exits too unless it traps exits.
- A process with `trap_exit(true)` receives
  `Delivery::Exit { pid, reason_atom, reason }`.
- A monitor receives `Delivery::Down { mref, object, reason_atom, reason }`;
  `object` is `DownObject::Pid` or `DownObject::Named { name, node }`.
- A supervisor applies the child's `RestartType` and restart intensity.

`SupervisorSpec::intensity(max_restarts, period)` takes a `Duration`; the
default is OTP's one restart per 5 seconds. OTP requires a positive period, so a zero period fails with
`SpecError::InvalidRestartPeriod` before any child starts. A transient child
restarts only after an abnormal exit; `normal` and `shutdown` are graceful.

`Child::service` takes a `ServiceSpec`, whose constructor returns fresh state
for the first process and every replacement. `Child::process` takes a factory
that returns a fresh `ProcessSpec`, because each spec owns its body.
`Child::supervisor` nests another `SupervisorSpec`.

`SupervisorStrategy` offers `OneForOne`, `OneForAll`, and `RestForOne`. Group
strategies stop the affected siblings in reverse order, wait for each according
to its `Shutdown` policy, and restart non-temporary children in forward order.
`Shutdown::Timeout(duration)` sends `shutdown` and escalates to `kill` after
the duration, `Shutdown::BrutalKill` kills at once, and `Shutdown::Infinity`
waits for as long as the child takes.

Startup follows OTP's initial-child contract. Children start in specification
order, and the call returns after all of them acknowledge initialization. The
first failure stops startup, stops the children that already started in
reverse order, and returns `SpecError::InitialChild { id, source }`. Its
`source` is a `SupervisorChildStartError`, such as
`SupervisorChildStartError::Spawn { source: SpawnError::InitFailed { .. } }`.

The returned `SupervisorHandle` manages named children while the tree runs:
`start_child`, `terminate_child`, `restart_child`, `delete_child`, `children`,
and `count_children`, each with a `_blocking` twin. Failures are
`SupervisorOperationError` values.

Keep ownership aligned with the tree's author. Rust-authored trees supervise
Rust services, process homes, and nested Rust supervisors. Put BEAM
`{M, F, A}` children under an Erlang or Elixir supervisor so OTP owns the
`start_link` handshake.

## Panic containment

DREAM catches unwinding panics at its native process boundaries:

- A BIF panic raises `error:rust_panic` in the calling BEAM process.
- A typed service, async, thread, or fiber panic exits that process with
  `{rust_panic, Message}`, where `Message` is a UTF-8 binary capped at 256
  bytes. A pending call to a service that panics fails with that reason. A
  panicking `terminate` still sends a stop-with-reply's reply first.
- A panic before initialization is acknowledged returns
  `SpawnError::InitFailed` with reason `rust_panic`.
- A panicking `Child` factory is a failed start, as a crashing start function
  is in OTP: `start_child` and `restart_child` return `StartFailed` with
  `SpawnError::FactoryPanicked`, and an automatic restart counts it against the
  restart intensity.

Links, monitors, and supervisors observe the resulting exit reason. Panic
containment requires unwinding: `Vm::start` returns `BootError::PanicAbort` when
the binary is built with `panic = "abort"`.

This is not a native-code security boundary. Memory corruption in unsafe code
or FFI, aborts, out-of-memory termination, fatal signals, and a second panic
during unwinding can still end the whole host process. Tasks that application
code spawns directly are outside DREAM's process boundary unless their failure
is routed back into a DREAM process. Do not panic from `Drop`: cancelling a
suspended fiber unwinds its stack so destructors run, and a destructor panic
during that unwind is a double panic.

## Timeouts and cancellation

Every request/reply operation takes an explicit `Duration`, and that one
deadline covers destination lookup, delivery, and the reply:

- `Node::call` and `call_blocking` retire their reply alias and server monitor
  when the deadline passes. A late reply is dropped; the server is not killed.
- `Node::eval`, `eval_mfa`, and their blocking forms kill the temporary BEAM
  process that runs the function and return `EvalError::Timeout`.
- `Node::compile_and_load` and `compile_and_load_blocking` apply one deadline
  to scanning, parsing, compiling, and loading. A stage that already finished
  is not rolled back.
- `Fiber::call` removes its pending reply and monitor and returns
  `FiberCallError::Timeout`; the target keeps running.

The async `Node` and `ProcessHandle` methods run their blocking counterpart on
Tokio's blocking pool. Dropping one of those futures does not cancel the
operation: it continues until it completes or its deadline passes. Choose
deadlines with that in mind.

The `_blocking` methods park the calling thread. Use them from an ordinary OS
thread or `tokio::task::spawn_blocking`. On a multi-thread Tokio worker DREAM
hands the worker off with `block_in_place`, so the rest of that task pauses;
prefer the async sibling there. A direct call on a current-thread Tokio runtime
panics, and so does a call from a DREAM scheduler thread or fiber; use the async
or fiber operation instead.

Cancelling a process body is cooperative except in a fiber:

- A killed fiber is dropped on its scheduler thread. Its stack unwinds and its
  destructors run.
- Async and thread bodies observe teardown when `recv` returns `None`, and
  should return promptly.
- DREAM cannot interrupt a blocking Rust or FFI call. A thread body stuck
  outside its mailbox continues until that call returns.

Call `Vm::stop` for the graceful, bounded shutdown path. See
[Embedding DREAM](embedding.md) for the difference between `stop` and drop.

## Testing failure paths

Match the public enum and decode the owned reason:

```rust
# use dreamvm::prelude::*;
# use dreamvm::process::SpawnError;
# fn example(node: &Node) {
let spec = ProcessSpec::async_task(|_ctx| async { Err(ProcessExit::stop("bad_config")) });
match node.spawn_process_blocking(spec) {
    Err(SpawnError::InitFailed { reason }) => {
        assert_eq!(reason.as_atom(), Some(atom("bad_config")));
    }
    other => panic!("expected an initialization failure, got {other:?}"),
}
# }
```
