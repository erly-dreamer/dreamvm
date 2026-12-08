# Messaging between Rust and BEAM processes

DREAM uses ordinary BEAM messages at the Rust boundary. Rust code adds static
types to a protocol without changing what Elixir, Erlang, or Gleam sends on the
wire. This page specifies `Delivery<T>`, `ReplyTo`, `IntoNodeDest`,
`ProcessHandle` scoping, links, monitors, exit signals, and timers.

For task-oriented walkthroughs and mailbox patterns (including phase-transition
stashing, `try_recv` draining, and deferred `ReplyTo` workflows), read the
[messaging guide](../../guides/actors/01-why-processes-and-first-actor.md). For the term shapes `Encode` and
`Decode` produce, see [Terms and the Rust codec](terms-and-codec.md).

## `Delivery<T>` and mailbox receives

`AsyncCtx::recv::<T>()` and `ThreadCtx::recv::<T>()` return
`Option<Delivery<T>>`, where `None` indicates process teardown so the body can
return cleanly. `Fiber::recv::<T>()` runs on the VM-owned coroutine stack and
returns `Delivery<T>` directly.

`Delivery<T>` decodes incoming terms as `T` when possible and classifies
standard OTP control envelopes:

| Variant | Message shape |
| --- | --- |
| `Call { msg, from }` | `{'$gen_call', {Pid, Tag}, Msg}` |
| `Cast(msg)` | `{'$gen_cast', Msg}` |
| `Exit { pid, reason_atom, reason }` | `{'EXIT', Pid, Reason}`, received by a process trapping exits |
| `Down { mref, object, reason_atom, reason }` | `{'DOWN', Ref, process, Pid \| {Name, Node}, Reason}` |
| `Signal(signal)` | Trapped `OsSignal` on a VM started with `VmConfig::os_signals(true)` |
| `Info(msg)` | Any other term that decodes as `T` |
| `NodeUp { node, info }` | `{nodeup, Node}` or `{nodeup, Node, Info}` from `net_kernel:monitor_nodes/1,2` |
| `NodeDown { node, info, reason }` | `{nodedown, Node}` or `{nodedown, Node, Info}` |
| `PgJoin { monitor, group, pids }` | `{Ref, join, Group, Pids}` from `pg:monitor/1,2` or `pg:monitor_scope/0,1` |
| `PgLeave { monitor, group, pids }` | `{Ref, leave, Group, Pids}` |
| `Foreign(term)` | Any unmatched term, retained as an `OwnedTerm` |
| `Unreadable` | A message the VM could not copy out of the mailbox |

Node and `pg` events are classified when the message does not decode as `T`, so
a custom `T` that matches their shape receives them as `Info(T)`. `NodeInfo`
carries the `connection_id` and `node_type` requested by the subscription
whether OTP formatted `Info` as a map or a list; `reason` is a
`NodeDownReason`, using `Other(term)` for transport reasons outside standard TCP
distribution.

Envelopes are checked first. A `$gen_call` or `$gen_cast` whose payload does
not decode as `T` is not unwrapped: the whole envelope is tried as `Info(T)`
and otherwise arrives as `Foreign(OwnedTerm)`. A foreign call carries no
`ReplyTo`, leaving the caller to time out.

`Unreadable` is the VM's report, never something a sender wrote: the message was
too large to copy or malformed. It has left the mailbox and its content is lost,
but the process keeps running and the messages after it still arrive. Async,
thread, and fiber receives all report it this way.

`reason` retains the exact exit reason as an `OwnedTerm`; `reason_atom` exposes
its atom name when the reason is an atom. In `Down`, `object` is
`DownObject::Pid(pid)` or `DownObject::Named { name, node }`. `Delivery<T>`
owns its storage, so it can live across fiber suspension or move across tasks
when `T: Send`.

## Reply now or later (`ReplyTo`)

`ReplyTo` carries the caller address and correlation tag of one `$gen_call`.
Replying consumes `ReplyTo`, preventing duplicate replies at compile time:

```rust
# use dreamvm::prelude::*;
# use dreamvm::messaging::ReplyTo;
# use dreamvm::process::AsyncCtx;
# fn example(ctx: &mut AsyncCtx, from: ReplyTo) {
let _ = ctx.reply(from, 42_i64);
# }
```

Async and thread bodies reply via `ctx.reply(from, value)` and fibers via
`fiber.reply(from, value)` so the process itself is the sender. When detached
work computes the answer, move `ReplyTo` into that work and answer via
`Node::reply`. A `TypedGenServer` returns
`TypedCallReply::NoReply` and extracts the capability with
`ServiceContext::take_reply_to` (or returns `TypedCallReply::defer(future)`). A deferred `ReplyTo` belongs to the
VM that received the call, including calls from remote BEAM nodes. Reply
through that VM. A different VM returns `SendError::ForeignReplyHandle`.

While a reply is outstanding, do not block the receive loop waiting on work
that calls back into the same process. Start detached work, keep receiving, and
reply when the result arrives.

## Send, cast, and call

Use `send` for a bare mailbox message (`handle_info`), `cast` for a
`{'$gen_cast', Message}` envelope (`handle_cast`), and `call` when a typed
`Request` expects `Request::Reply`:

```rust
# use dreamvm::prelude::*;
# use std::time::Duration;
# #[derive(Clone, Decode, Encode, Request)]
# #[term(tuple)]
# #[reply(i64)]
# struct Add { left: i64, right: i64 }
# async fn example(process: &ProcessHandle) -> Result<(), Box<dyn std::error::Error>> {
process.send(atom("refresh")).await?;
process.cast(atom("flush")).await?;

let reply = process
    .call(Add { left: 20, right: 22 }, Duration::from_secs(2))
    .await?;
# let _ = reply;
# Ok(())
# }
```

`Node` exposes the same operations for destinations that are not a
`ProcessHandle`:

```rust
# use dreamvm::prelude::*;
# use std::time::Duration;
# #[derive(Clone, Decode, Encode, Request)]
# #[term(tuple)]
# #[reply(i64)]
# struct Add { left: i64, right: i64 }
# async fn example(node: &Node) -> Result<(), Box<dyn std::error::Error>> {
node.send(atom("worker"), atom("refresh")).await?;
node.cast(atom("worker"), atom("flush")).await?;

let reply = node
    .call(atom("worker"), Add { left: 20, right: 22 }, Duration::from_secs(2))
    .await?;
# let _ = reply;
# Ok(())
# }
```

`send` and `cast` are fire-and-forget. Sending to a dead pid succeeds and drops
the message, matching BEAM semantics; sending to an unregistered name returns
`SendError::NotRegistered`. Calls monitor the server and report
`CallError::ServerDown` with `noproc` or the server's exit reason; see
[Failures, exits, and cancellation](lifecycle.md#calls-are-message-protocols).

Blocking callers use `send_blocking`, `cast_blocking`, and `call_blocking` on
ordinary OS threads or `tokio::task::spawn_blocking`, never on a DREAM
scheduler thread or fiber.

Inside a native process, outbound sends and calls originate from that process's
own pid (`AsyncCtx::{send, call}`, `ThreadCtx::{send, call}`, and
`Fiber::{send, cast, call}`):

```rust
# use dreamvm::prelude::*;
# use std::time::Duration;
# #[derive(Clone, Decode, Encode, Request)]
# #[term(tuple)]
# #[reply(i64)]
# struct Add { left: i64, right: i64 }
# use dreamvm::process::Fiber;
# fn example(fiber: &mut Fiber<'_>, worker: Pid) -> Result<(), Box<dyn std::error::Error>> {
fiber.send(&worker, atom("refresh"))?;
let reply = fiber.call(&worker, Add { left: 1, right: 2 }, Duration::from_secs(2))?;
# let _ = reply;
# Ok(())
# }
```

`Fiber::call` parks the fiber until the reply arrives, monitors the server, and
reports `FiberCallError::ServerDown(reason)`, `Timeout`, or `CallingSelf`.
Every SDK timeout is a `Duration`; a value exceeding the clock's representable
horizon (such as `Duration::MAX`) waits indefinitely, matching Erlang's
`infinity`.

## Choose a destination (`IntoNodeDest`)

`Node` operations accept any `IntoNodeDest`:

- `ProcessHandle` or `SupervisorHandle`;
- `Atom` or `&str` for a locally registered name (a `&str` longer than an atom
  allows returns `NodeDestError::InvalidName` as the operation's
  `Destination` error);
- `(Atom, NodeName)` for a registered name on a named node;
- `NodeDest::global(name)` for `{global, Name}`; and
- `NodeDest::via(module, name)` for `{via, Module, Name}`.

`global` and `via` names are `OwnedTerm` values resolved through
`Module:whereis_name/1` on each use. A call's deadline covers that lookup; a
send or cast waits at most `RESOLVE_TIMEOUT` (five seconds). Lookup failures
return `SendError::Resolve` or `CallError::Resolve`. Inspect a `NodeDest` (for
example inside `MultiCallOutcome`) with `as_process`, `as_local_name`,
`as_name_on_node`, `as_global`, or `as_via`.

On a distributed `NamedVm`, sends to `{Name, Node}` or remote pids (and
deferred replies to remote callers) travel over distribution. On a local-only
`Vm`, remote destinations return `NodeDestError::RemoteUnsupported` or
`NodeDestError::RemotePidUnsupported`. Direct `Node::call` targets local
processes on the owning node.

`ProcessHandle` binds to the `Vm` that minted it. Passing a handle to another
in-process `Vm` returns `NodeDestError::ForeignProcessHandle` rather than
routing to a colliding local pid number. Equality and hashing on
`ProcessHandle` and `Node` read only the VM identity and pid:

```rust
# use std::collections::HashSet;
# use dreamvm::prelude::*;
# fn main() -> Result<(), Box<dyn std::error::Error>> {
let vm = Vm::start_blocking(VmConfig::new())?;
let worker = vm
    .node()
    .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
        while ctx.recv::<()>().await.is_some() {}
        Ok(())
    }))?;
#[allow(clippy::mutable_key_type)] // equality and hash read only VM identity and pid
let workers: HashSet<ProcessHandle> = HashSet::from([worker.clone()]);
assert!(workers.contains(&worker));
# assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
# Ok(())
# }
```

To bind a decoded `Pid` to a local `Node`:

```rust
# use dreamvm::prelude::*;
# fn example(node: &Node, pid: &Pid) -> Result<(), Box<dyn std::error::Error>> {
let process = node.try_assume_pid_scope(pid)?;
process.send_blocking(atom("hello"))?;
# Ok(())
# }
```

`try_assume_pid_scope` checks node and incarnation identity without probing
liveness, returning `PidScopeError::NotLocal` for foreign or prior-incarnation
pids. `handle.pid()` returns the canonical `Pid` built from the node's current
identity. Inside a process, `AsyncCtx`, `ThreadCtx`, and `Fiber` accept a
`ProcessHandle`, `Pid`, `Atom`, or `&str` destination.

## Timed and non-blocking receives

Every process home provides `receive ... after` and non-blocking mailbox drains:

```rust
# use dreamvm::prelude::*;
# use dreamvm::process::{Fiber, RecvTimeout};
# use std::time::Duration;
# fn example(fiber: &mut Fiber<'_>) {
match fiber.recv_timeout::<String>(Duration::from_millis(500)) {
    Ok(Delivery::Info(text)) => println!("got {text}"),
    Ok(_) => {}
    Err(RecvTimeout) => println!("idle"),
}
# }
```

`AsyncCtx::recv_timeout` and `ThreadCtx::recv_timeout` return
`Result<Delivery<T>, RecvTimeout>`. For non-blocking drains of already-queued
messages, `AsyncCtx::try_recv` and `ThreadCtx::try_recv` return
`TryRecvError::Empty` or `TryRecvError::Closed`, and `Fiber::try_recv` returns
`Option<Delivery<T>>`.

## Links, monitors, exit signals, and timers

### Links and monitors

`ProcessSpec::link_to_parent(handle)` links the spawned process atomically at
birth, and `trap_exit(true)` converts linked exits into `Delivery::Exit`:

```rust
# use dreamvm::prelude::*;
# fn example(node: &Node, parent: ProcessHandle) -> Result<(), Box<dyn std::error::Error>> {
let worker = ProcessSpec::async_task(|mut ctx| async move {
    while let Some(delivery) = ctx.recv::<String>().await {
        if let Delivery::Exit { pid, reason, .. } = delivery {
            eprintln!("{pid} exited with {reason:?}");
            return Ok(());
        }
    }
    Ok(())
})
.registered(atom("worker"))
.link_to_parent(parent)
.trap_exit(true);
node.spawn_process_blocking(worker)?;
# Ok(())
# }
```

At runtime, `AsyncCtx`, `ThreadCtx`, `Fiber`, and `ServiceContext` (monitors)
expose `link`, `unlink`, `monitor` (returning `ProcessMonitor`), and
`demonitor`, reporting `ProcessEffectError`:

```rust
# use dreamvm::prelude::*;
# use dreamvm::process::AsyncCtx;
# async fn example(ctx: &mut AsyncCtx, worker: Pid) -> Result<(), Box<dyn std::error::Error>> {
let monitor = ctx.monitor(&worker)?;

while let Some(delivery) = ctx.recv::<String>().await {
    if let Delivery::Down { mref, reason, .. } = delivery {
        if &mref == monitor.reference() {
            eprintln!("worker down: {reason:?}");
            break;
        }
    }
}
ctx.demonitor(&monitor)?;
# Ok(())
# }
```

Semantics match `erlang:link/1`, `unlink/1`, `monitor/2`, and `demonitor/1`:

- Linking a missing pid returns `ProcessEffectError::NoProcess` unless the
  caller traps exits, in which case `{'EXIT', Pid, noproc}` is queued.
- Monitoring a missing pid returns `ProcessMonitor` and queues an immediate
  `DOWN` with reason `noproc`.
- Unlinking an absent link succeeds.
- `demonitor` suppresses in-flight local `DOWN` signals without flushing a
  `DOWN` already in the caller's mailbox.
- On a VM without distribution, remote pids return
  `ProcessEffectError::RemoteUnsupported`; after shutdown, operations return
  `ProcessEffectError::VmStopped`.

### Exit signals (`exit/2`)

`ctx.exit(&pid, reason)` and `fiber.exit(&pid, reason)` send an exit signal
whose reason is an `OwnedTerm`, `Atom`, or `&str` atom name:

```rust
# use dreamvm::prelude::*;
# use dreamvm::process::AsyncCtx;
# fn example(ctx: &AsyncCtx, worker: &Pid) -> Result<(), Box<dyn std::error::Error>> {
ctx.exit(worker, "maintenance")?;
# Ok(())
# }
```

Untrapped targets ignore external `normal` and exit on other reasons; trapping
targets receive `Delivery::Exit`. `kill` is untrappable and observed by links
and monitors as `killed`. Signals preserve causal FIFO order with messages sent
between the same pair of processes.

### Timers

`AsyncCtx`, `ThreadCtx`, `ServiceContext`, and `Fiber` share VM timer-wheel
operations (`ServiceContext` provides `send_after`, `start_timer`, and
`cancel_timer`; `AsyncCtx`, `ThreadCtx`, and `Fiber` additionally provide
`read_timer`):

- `send_after`: delivers the bare message after a delay (`erlang:send_after/3`);
- `start_timer`: delivers `{timeout, TimerRef, Message}` (`erlang:start_timer/3`);
- `read_timer(&timer)`: returns remaining `Option<Duration>` (`AsyncCtx`,
  `ThreadCtx`, and `Fiber`); and
- `cancel_timer(&timer)`: cancels the timer and returns remaining
  `Option<Duration>`.

```rust
# use dreamvm::prelude::*;
# use std::time::Duration;
# use dreamvm::process::AsyncCtx;
# fn example(ctx: &AsyncCtx) -> Result<(), Box<dyn std::error::Error>> {
let timer = ctx.start_timer(ctx.pid(), atom("sweep"), Duration::from_secs(1))?;
if let Some(left) = ctx.read_timer(&timer)? {
    println!("sweep in {left:?}");
}
ctx.cancel_timer(&timer)?;
# Ok(())
# }
```

On `AsyncCtx`, `ThreadCtx`, and `ServiceContext` the parameter order is
`(dest, msg, delay)`; on `Fiber` it is the same. Timers addressed
to a pid cancel automatically when that process exits; timers addressed to a
registered name resolve the name when firing. Foreign timer references return
`ProcessEffectError::ForeignTimer`, foreign handles return
`ProcessEffectError::ForeignProcessHandle`, and timer-worker startup failure
returns `ProcessEffectError::TimerWorkerSpawn`.

For supervision, restart strategies, and exit reasons, see
[Failures, exits, and cancellation](lifecycle.md).
