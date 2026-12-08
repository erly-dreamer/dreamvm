# Failures, exits, and cancellation

Rust errors, BEAM exceptions, and process exits carry distinct meanings. Keep
recoverable application outcomes in the message protocol, return typed Rust
errors to Rust callers, and exit a process when its supervisor should decide
how to recover.

For task-oriented walkthroughs, read
[Errors and lifecycle](../../guides/errors-and-lifecycle.md) and
[Supervision](../../guides/supervision.md). For process-home selection, see
[Choose where native Rust runs](process-homes.md).

## What crosses each boundary

| Boundary | Success | Failure seen by the caller |
| --- | --- | --- |
| `Vm::start` | Running `Vm` | `BootError` |
| `Vm::stop` | `ShutdownOutcome`: `Drained`, `TimedOut`, or `Halted { status }` | `ShutdownError` if the async host task is cancelled or panics |
| `Node::intern_atom` | `Atom` | `AtomInternError` |
| `Node::make_ref` | `Ref` minted by that VM | `ReferenceMintError::VmStopped` |
| `Node::send`, `Node::cast` | Message queued | `SendError` |
| `OwnedTerm::decode` | Rust value | `DecodeError` |
| Native BIF | BEAM term (or `{ok, T}` / `{error, E}` for typed `Result`) | BEAM exception in the calling process |
| `Node::eval`, `Node::eval_mfa` | Decoded Rust value | `EvalError` |
| `Node::compile_and_load` | Loaded module `Atom` | `CompileError` |
| Typed BEAM import | Declared Rust return type | `ImportError` |
| `Node::call` | `Request::Reply` | `CallError` |
| `Node::multi_call` | One `MultiCallOutcome` per destination, in order | A `CallError` inside each failed outcome |
| `ProcessHandle::wait` and its variants | Exit reason as an `OwnedTerm` | `WaitError` |
| `Node::spawn_process`, `spawn_service`, `spawn_service_once` | `ProcessHandle` | `SpawnError` |
| Process body | `Ok(())` exits `normal` | `Err(ProcessExit)` exits with its reason |
| `Node::spawn_supervisor` | `SupervisorHandle` | `SpecError` |

Match the error enum rather than parsing its `Display` text. Every error type
here implements `std::error::Error` and exposes wrapped causes via `source()`.

## Decode errors

A value whose shape does not match its target Rust type fails with
`DecodeError`. At call and eval boundaries the raw term is retained alongside
the error so callers can inspect it or try another type without running BEAM
code again:

- `CallError::Decode { source, error }` and `EvalError::Decode { source, error }`
  keep the reply in `source`.
- `CallError::DecodeRejected { source, error }` reports a reply with the right
  outer shape whose inner handle could not be projected, such as a resource of
  another type.
- `ImportError::Decode(error)` and `ImportError::ResultDecode(failure)` report
  typed import return decode mismatches.

A `TypedGenServer` answers only the requests listed in its `calls![...]` or
`async_calls![...]` declaration. A `$gen_call` matching none of them stops the
service with `{bad_call, Request}`, runs `terminate` with that reason, and
reports `CallError::ServerDown` to the caller's monitor. A cast whose payload
does not decode as `Cast` is offered to `handle_info` as `{'$gen_cast', Msg}`;
a message that decodes as neither is dropped.

## BEAM exceptions in Rust

`Node::eval` runs an exported function in a fresh BEAM process. If that code
raises, the result is `EvalError::Raised` carrying the exception class, exact
reason term, and symbolic stacktrace:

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
    Err(EvalError::Raised {
        class,
        reason,
        stacktrace,
    }) => {
        eprintln!(
            "billing:total raised {}: {reason:?} ({stacktrace:?})",
            class.as_str()
        );
    }
    Err(other) => eprintln!("eval failed: {other}"),
}
# }
```

`ExceptionClass` is `Error`, `Exit`, or `Throw`, and both `reason` and
`stacktrace` remain `OwnedTerm` values. `stacktrace` carries the symbolic
stacktrace when available; `Node::eval`'s isolated evaluation path currently
returns an empty list `[]`. Missing exports return `EvalError::Undef`, and a VM
without BEAM execution returns `EvalError::Unavailable`.

An argument or returned value too large for the VM to copy is
`EvalError::Encode(CoreEncodeError::SystemLimit)`. A value of another type than
you asked for is `EvalError::ResultDecode` or `EvalError::Decode`, which keep
the returned term. `EvalError::InvalidReply` means the returned term itself was
malformed.

Typed imports report raised exceptions as `ImportError::Raised(BeamException)`
alongside `Undef`, `Timeout`, `Unavailable`, `Domain`, and `ResultDecode`; see
[Calling BEAM functions from Rust](imports.md). Tagged application return
tuples such as `{:error, :not_found}` are ordinary return values, not raised
exceptions.

## Calls are message protocols

`Node::call` sends a `$gen_call` message, monitors the server, and waits for a
typed reply:

- an absent pid or unregistered name returns `CallError::ServerDown` with
  reason `noproc`;
- a server that exits before replying returns `CallError::ServerDown` with its
  exact exit reason;
- reaching the deadline retires the reply alias and monitor and returns
  `CallError::Timeout` while leaving the server running;
- a process calling itself returns `CallError::CallingSelf`; and
- a call that could not run on this side returns
  `CallError::WorkerUnavailable`: the VM is at its process limit, or the
  process making the call was killed.

`CallError::VmStopped` always means the VM itself has stopped.

`global` and `via` destinations resolve through `Module:whereis_name/1` inside
the call's deadline, reporting `CallError::Resolve(ResolveError::Eval { .. })`
or `ResolveError::NotPid`. A handle from another in-process VM returns
`CallError::Destination(NodeDestError::ForeignProcessHandle { .. })`.

`Node::multi_call` sends one request to several independent `NodeDest`
destinations under a shared deadline and returns one `MultiCallOutcome` per
input in order:

```rust
# use dreamvm::prelude::*;
# use dreamvm::process::NodeDest;
# use std::time::Duration;
# #[derive(Clone, Encode, Decode, Request)]
# #[term(tuple)]
# #[reply(u64)]
# struct Ping { sequence: u64 }
# async fn example(node: &Node, workers: Vec<ProcessHandle>) {
let destinations = workers.into_iter().map(NodeDest::process);
for outcome in node.multi_call(destinations, Ping { sequence: 1 }, Duration::from_secs(2)).await {
    let (destination, result) = outcome.into_parts();
    match result {
        Ok(reply) => println!("{destination:?} replied {reply}"),
        Err(error) => eprintln!("{destination:?} failed: {error}"),
    }
}
# }
```

Each destination waits on its own blocking worker, so size fan-out lists
accordingly. Sends (`Node::send`, `ProcessHandle::send`) succeed and drop the
payload when targeting a dead pid, while unregistered names return
`SendError::NotRegistered`.

## Waiting for a process to exit

`ProcessHandle::wait` attaches a monitor and returns the exit reason as an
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

If the process already exited before `wait` attaches its monitor, the reason is
`noproc`. When a short-lived child may finish before a separate `wait` call,
spawn and monitor atomically with `Node::spawn_monitored` or
`Node::spawn_service_monitored`. The returned `BirthMonitorReceipt` installs
the monitor before the child's first turn runs, so `receipt.wait().await`
observes the child's actual exit reason. Dropping `BirthMonitorReceipt`
demonitors cleanly and leaves the child running:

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

`wait_timeout(duration)` unregisters the monitor at the deadline and returns
`WaitError::Timeout` without stopping the target:

```rust
# use dreamvm::prelude::*;
# use std::time::Duration;
# async fn example(worker: &ProcessHandle) -> Result<(), Box<dyn std::error::Error>> {
let reason = worker.wait_timeout(Duration::from_secs(5)).await?;
# let _ = reason;
# Ok(())
# }
```

Async `wait` methods run on Tokio's blocking pool, so dropping their future
does not cancel the underlying wait before completion or timeout; prefer
`wait_timeout` when callers may abandon the wait. `wait_blocking` and
`wait_timeout_blocking` are the synchronous OS-thread counterparts.

Besides `Timeout`, the wait errors say which side gave out. The last four do
not affect the process you were waiting for:

| `WaitError` | What happened |
| --- | --- |
| `VmStopped` | The VM stopped before the exit reason arrived |
| `ProcessClosed` | The process doing the waiting was killed; the VM still runs |
| `WorkerLimit` | The VM is at its process limit |
| `WorkerSpawn` | The operating system could not start a thread for the wait |
| `WorkerPanicked` | The waiting thread panicked |

## Returning from native code

### Native BIFs

A native BIF returns a term or raises a BEAM exception in the calling process
without blocking the normal scheduler thread; see
[Write Rust functions that BEAM code can call](native-functions.md) and
[Choose where native Rust runs](process-homes.md).

### Process homes (`ProcessExit`)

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

`Ok(())` and `ProcessExit::normal()` exit with `normal`,
`ProcessExit::shutdown()` exits with `shutdown`,
`ProcessExit::shutdown_with(detail)` exits with `{shutdown, detail}`, and
`ProcessExit::stop(reason)` exits with an abnormal atom reason (non-atom
`OwnedTerm` values normalize to `stopped`; use a `TypedGenServer` stop action
when the exit reason must carry an arbitrary compound term).

Startup acknowledgement completes when the body calls `ready()`, first
receives, sleeps, calls, or applies, or returns:

- returning `Err` before acknowledgement yields `SpawnError::InitFailed { reason }`;
- panicking before acknowledgement yields `SpawnError::InitFailed` with reason
  `rust_panic`;
- exceeding `ProcessSpec::init_timeout` (default 5s) kills the process and
  returns `SpawnError::InitTimeout`; and
- VM shutdown before acknowledgement returns `SpawnError::VmStopped`.

### Typed services and `Node::spawn_service_once`

`TypedGenServer` callbacks return `TypedCallReply` or `TypedAction`:

| Value | OTP return shape |
| --- | --- |
| `TypedCallReply::Reply(value)` | `{reply, Reply, State}` |
| `TypedCallReply::ReplyHibernate(value)` | `{reply, Reply, State, hibernate}` |
| `TypedCallReply::ReplyTimeout { reply, after }` | `{reply, Reply, State, Timeout}` |
| `TypedCallReply::NoReply` | `{noreply, State}` (reply later via `ReplyTo`) |
| `TypedCallReply::NoReplyTimeout { after }` | `{noreply, State, Timeout}` |
| `TypedCallReply::stop(reply, reason)` | `{stop, Reason, Reply, State}` |
| `TypedCallReply::stop_noreply(reason)` | `{stop, Reason, State}` |
| `TypedAction::Continue` | `{noreply, State}` |
| `TypedAction::Hibernate` | `{noreply, State, hibernate}` |
| `TypedAction::Timeout { after }` | `{noreply, State, Timeout}` |
| `TypedAction::stop(reason)` | `{stop, Reason, State}` |

Receive timeouts invoke `TypedGenServer::handle_timeout` when no message
arrives within `after` (`Duration::ZERO` fires only when the mailbox is empty).
Stop reasons accept `OwnedTerm`, `Atom`, or `&str` atom text, run `terminate`
before delivering a stop-with-reply response, and become the process exit
reason.

`ServiceSpec::typed`, `typed_with_init`, and `typed_async` factories may return
`Service` or `Result<Service, E>` (encoding `Err(e)` into
`SpawnError::InitFailed { reason }`, or `badarg` if unencodable; factory panics
return `SpawnError::FactoryPanicked { message }`, and
an async builder with `init_timeout(timeout)` returns `SpawnError::InitTimeout`).

When a pre-constructed `TypedGenServer` instance owns non-cloneable resources
and is started once outside a restarting supervisor, pass it directly to
`Node::spawn_service_once(service)` (or `Node::spawn_service_once_blocking(service)`).
Services with reconstructible caches implement `TypedHibernate` and start via
`ServiceSpec::builder(factory).hibernate(after).build()` (raw services use
`raw::Hibernate` with `ServiceSpec::gen_server_builder`), or
`Node::spawn_hibernating_service_once` for a value started once.

## Links, monitors, and supervisors

Abnormal exits after startup follow OTP rules:

- Linked processes exit unless trapping exits (`Delivery::Exit { pid, reason_atom, reason }`).
- Monitors deliver `Delivery::Down { mref, object, reason_atom, reason }`
  (`DownObject::Pid` or `DownObject::Named { name, node }`).
- Supervisors apply `RestartType` and `SupervisorSpec::intensity(max_restarts, period)`
  (default 1 restart per 5s; zero `period` fails with
  `SpecError::InvalidRestartPeriod`).

`Child::service` takes a cloneable `ServiceSpec`, `Child::process` takes a
factory returning a fresh `ProcessSpec`, and `Child::supervisor` nests another
`SupervisorSpec`. `SupervisorStrategy::{OneForOne, OneForAll, RestForOne}` and
`Shutdown::{Timeout, BrutalKill, Infinity}` match OTP `supervisor` ordering.

Initial children start sequentially; if a child fails startup, already-started
siblings stop in reverse order and `spawn_supervisor` returns
`SpecError::InitialChild { id, source }` (`SupervisorChildStartError`). Running
trees support `start_child`, `terminate_child`, `restart_child`, `delete_child`,
`children`, and `count_children` (and `_blocking` twins) on `SupervisorHandle`,
reporting `SupervisorOperationError`. After a child crashes,
`wait_for_restart(id, &crashed_pid, timeout)` returns the replacement once it
has finished starting, `TimedOut` at the deadline, or `SupervisorStopped` when
the supervisor gave up. `SupervisorHandle::is_alive` turns `false` as soon as
operations start failing with `SupervisorStopped`. Keep BEAM `{M, F, A}`
children under OTP supervisors so OTP owns their `start_link` handshake.

## Replacing BEAM code under running processes

Loading a new version of an Erlang or Elixir module does not restart the
processes that use it. DREAM, like OTP, keeps up to two versions of a module:
*current* and *old*. A process keeps running the old version until it makes a
module-qualified call, such as `my_module:loop(State)`, which enters the current
one.

*Purging* removes the old version, and can end processes:

| Call | If a process still uses the old version |
| --- | --- |
| `code:soft_purge(Module)` | Returns `false`; the process and the old version stay |
| `code:purge(Module)` | Kills the process and returns `true` |

A process killed by a purge exits with reason `killed`. Its links, monitors, and
supervisor see an ordinary abnormal exit, so handle it as you would any other
crash. A process that calls a fun from the old version during a purge waits for
the purge to finish. If the old version stays, the call goes ahead.

## Panic containment

DREAM catches unwinding Rust panics at native boundaries:

- BIF panics raise `error:rust_panic` in the calling BEAM process.
- Service, async, thread, or fiber panics exit that process with
  `{rust_panic, Message}` (UTF-8 binary capped at 256 bytes).
- A panic in a registered service constructor (`register_service!`) makes
  `dreamvm_native:spawn_link/2,3` (`DreamVM.Native.spawn_link/2,3`) return
  `{error, {rust_panic, Message}}`.
- A Rustler NIF panic raises `error:nif_panicked`, as on stock Rustler.
- These rules also hold for a crate that `dreamvm dev` loads as a hot-reload
  leaf: its panics are caught inside the leaf and reported the same way.
- Pre-acknowledgement panics return `SpawnError::InitFailed` (`rust_panic`),
  and panicking `Child` factories return `SpawnError::FactoryPanicked` (counted
  against restart intensity on automatic restarts).

Panic containment requires `panic = "unwind"` (`BootError::PanicAbort` rejects
aborting binaries) and is not a sandbox against UB in `unsafe` FFI, `abort`,
OOM, or double panics inside `Drop` when unwinding a cancelled fiber stack.

## Timeouts and cancellation commit boundaries

- `Node::call` / `Fiber::call`: timeout retires only the caller's alias and
  monitor; the server continues running.
- A call's timeout starts when you make the call and covers finding the
  destination, encoding the request, and waiting for the reply. A call that
  expires before it is sent, as one with `Duration::ZERO` does, never reaches
  the server. For `Node::multi_call` the timeout also covers producing the
  destinations from the iterator you pass.
- `Node::eval` / `eval_mfa`: timeout kills the isolated BEAM helper process and
  returns `EvalError::Timeout`.
- `Node::compile_and_load`: one deadline covers scan, parse, compile, and load
  without rolling back completed stages.
- Dropping an async `Node` or `ProcessHandle` blocking-pool future does not
  abort an already-dispatched operation before completion or deadline.
- Process teardown drops a killed `Fiber` on its scheduler thread (unwinding
  its stack) and causes `AsyncCtx::recv` / `ThreadCtx::recv` to return `None`.
  Blocking OS/FFI calls on a `thread` home cannot be preempted mid-syscall.
- `Vm::stop`: one `VmConfig::drain_timeout` covers supervisors, OTP
  applications, and the remaining processes. At the deadline a supervisor kills
  the children it still has, even those with `Shutdown::Infinity`. Stop hooks
  and `thread` home joins still complete after it.
- Once `Vm::stop` begins, bounded drain continues even if the awaiting host
  task is cancelled; see [Embed DREAM in a Rust application](embedding.md).

## Testing failure paths

Match the typed error enum and inspect the `OwnedTerm` exit reason:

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
