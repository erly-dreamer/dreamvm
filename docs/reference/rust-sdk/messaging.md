# Messaging between Rust and BEAM processes

DREAM uses ordinary BEAM messages at the Rust boundary. Rust code can add
types to a protocol without changing what Elixir, Erlang, or Gleam sends on the
wire. This page covers typed requests, mailbox delivery, destinations, replies,
links, monitors, exit signals, and timers.

The examples import `dreamvm::prelude::*`. See
[Terms and the codec](terms-and-codec.md) for the term shapes `Encode` and
`Decode` produce.

## Define a request once

A request type describes both the message and its reply:

```rust
use dreamvm::prelude::*;

#[derive(Clone, Decode, Encode, Request)]
#[term(tuple)]
#[reply(i64)]
struct Add {
    left: i64,
    right: i64,
}
```

`#[term(tuple)]` encodes this struct as the tagged tuple `{add, Left, Right}`,
which Elixir or Erlang code can send directly. The `Request` derive ties the
request to its `i64` reply, so callers do not repeat the expected result type.
The request must implement `Encode`, and the reply both `Encode` (for the
server) and `Decode` (for a Rust caller).

## Serve calls from a native process

This async process receives calls and replies as itself:

```rust
use dreamvm::prelude::*;
use std::time::Duration;

#[derive(Clone, Decode, Encode, Request)]
#[term(tuple)]
#[reply(i64)]
struct Add {
    left: i64,
    right: i64,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start_blocking(VmConfig::new())?;
    let adder = vm.node().spawn_process_blocking(
        ProcessSpec::async_task(|mut ctx| async move {
            while let Some(delivery) = ctx.recv::<Add>().await {
                match delivery {
                    Delivery::Call { msg, from } => {
                        // A caller that timed out may be gone; its reply is dropped.
                        let _ = ctx.reply(from, msg.left + msg.right);
                    }
                    Delivery::Foreign(term) => eprintln!("adder ignored {term:?}"),
                    _ => {}
                }
            }
            Ok(())
        })
        .registered(atom("adder")),
    )?;

    let answer = adder.call_blocking(Add { left: 20, right: 22 }, Duration::from_secs(2))?;
    assert_eq!(answer, 42);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

Async and thread contexts return `Option<Delivery<T>>`: `None` means the
process has been torn down and the body should finish. A fiber is the VM-side
process itself, so `Fiber::recv` returns a `Delivery<T>` directly:

```rust
# use dreamvm::prelude::*;
# #[derive(Clone, Decode, Encode, Request)]
# #[term(tuple)]
# #[reply(i64)]
# struct Add { left: i64, right: i64 }
let spec = ProcessSpec::fiber(|fiber| loop {
    match fiber.recv::<Add>() {
        Delivery::Call { msg, from } => {
            let _ = fiber.reply(from, msg.left + msg.right);
        }
        Delivery::Foreign(term) => eprintln!("adder ignored {term:?}"),
        _ => {}
    }
})
.registered(atom("adder"));
# let _ = spec;
```

Thread processes use the same match with `ctx.recv::<Add>()`, which blocks the
process's own OS thread. See [Where Rust code runs](process-homes.md) before
choosing a home.

## Understand `Delivery<T>`

A mailbox can receive any BEAM term. `Delivery<T>` decodes the message as `T`
when it can and recognizes the standard OTP envelopes around it:

| Variant | Message shape |
| --- | --- |
| `Call { msg, from }` | `{'$gen_call', {Pid, Tag}, Msg}` |
| `Cast(msg)` | `{'$gen_cast', Msg}` |
| `Exit { pid, reason_atom, reason }` | `{'EXIT', Pid, Reason}`, received by a process trapping exits |
| `Down { mref, object, reason_atom, reason }` | `{'DOWN', Ref, process, Pid \| {Name, Node}, Reason}` |
| `Info(msg)` | any other term that decodes as `T` |
| `NodeUp { node, info }` | `{nodeup, Node}` or `{nodeup, Node, Info}` from `net_kernel:monitor_nodes/1,2` |
| `NodeDown { node, info, reason }` | `{nodedown, Node}` or `{nodedown, Node, Info}` |
| `PgJoin { monitor, group, pids }` | `{Ref, join, Group, Pids}` from `pg:monitor/1,2` or `pg:monitor_scope/0,1` |
| `PgLeave { monitor, group, pids }` | `{Ref, leave, Group, Pids}` |
| `Foreign(term)` | anything else, kept as an `OwnedTerm` |

Node and `pg` events are recognized only when the message does not decode as
`T`, so a `T` that matches them still receives them as `Info`. `NodeInfo`
carries the `connection_id` and `node_type` that the subscription asked for,
whether OTP sent `Info` as a map or a list; `reason` is the `nodedown_reason`
as a `NodeDownReason`, with `Other(term)` for reasons outside the standard
TCP distribution's set.

The envelopes are checked first. A call or cast whose payload does not decode
as `T` is not unwrapped: the whole message is decoded as an `Info(T)` if it
can be, and otherwise arrives as `Foreign`. A foreign call carries no
`ReplyTo`, so ignoring it leaves the caller to time out.

`reason` is the exact exit reason as an `OwnedTerm`; `reason_atom` is its name
when the reason is an atom, for a quick match on `normal` or `shutdown`. In
`Down`, `object` is the monitored target: `DownObject::Pid(pid)` or
`DownObject::Named { name, node }` for a registered-name monitor.

`Delivery<T>` owns its data, so a delivery can be kept while a fiber
suspends, or moved to another task when `T` is `Send`.

## Reply now or later

`ReplyTo` carries the caller and the correlation tag of one call. A reply
consumes it, which rules out replying twice:

```rust
# use dreamvm::prelude::*;
# use dreamvm::messaging::ReplyTo;
# use dreamvm::process::AsyncCtx;
# fn example(ctx: &mut AsyncCtx, from: ReplyTo) {
let _ = ctx.reply(from, 42_i64);
# }
```

Async and thread bodies reply through their context and fibers through
`fiber.reply(from, value)`, so the process itself is the sender. When the
answer is produced elsewhere, move the `ReplyTo` into that work and answer with
`Node::reply` (or `reply_blocking`). A typed service returns
`TypedCallReply::NoReply` and takes the capability with
`ServiceContext::take_reply_to`.

While a reply is outstanding, do not block the receive loop on work that calls
back into the same process. That is the cyclic-call deadlock of a `GenServer`
calling itself. Start the work independently, keep receiving, and reply when
its result arrives.

## Send, cast, and call

Use `send` for a bare mailbox message, `cast` for a `gen_server` cast, and
`call` when a typed reply is part of the protocol:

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

`Node` has the same operations for a destination that is not a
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

`send` delivers its value unchanged, so a `gen_server` handles it in
`handle_info`. `cast` wraps it in `{'$gen_cast', Message}`, so the same server
handles it in `handle_cast`. Both are fire-and-forget. A send to a dead pid
succeeds and is dropped, as on the BEAM, while a send to a name with no
registered process returns `SendError::NotRegistered`, as `Name ! Msg` raises
`badarg`. Calls monitor the server and report `CallError::ServerDown` with
`noproc` or the server's exit reason; see
[Failures, exits, and cancellation](lifecycle.md#calls-are-message-protocols).

Blocking callers use `send_blocking`, `cast_blocking`, and `call_blocking`.
Run them on an ordinary OS thread or Tokio's blocking pool, not on a DREAM
scheduler or fiber.

Inside a process, sends and calls go out from that process's own pid:
`AsyncCtx::send` and `call`, `ThreadCtx::send` and `call`, and `Fiber::send`,
`cast`, and `call`:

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

`Fiber::call` parks the fiber until the reply arrives, monitors the server,
and reports `FiberCallError::ServerDown(reason)` with `noproc` or the server's
exit reason, `Timeout`, or `CallingSelf`, the same cases as `CallError`. A
timeout removes the pending reply and monitor; the server
keeps any work it already accepted.

Every SDK timeout, for a call, an eval, a receive, a timer or a wait, is a
`Duration`. One too long for the clock to represent, such as `Duration::MAX`,
never expires, as Erlang's `infinity` does.

## Choose a destination

`Node` operations accept any `IntoNodeDest`:

- a `ProcessHandle` returned by a spawn, or a `SupervisorHandle`;
- an `Atom` or `&str` for a locally registered name;
- `(Atom, NodeName)` for a name registered on a named node;
- `NodeDest::global(name)` for `{global, Name}`; and
- `NodeDest::via(module, name)` for `{via, Module, Name}`.

`global` and `via` names are `OwnedTerm` values. They resolve through the
registry's `whereis_name/1` on every use, like `gen:call/4`. A call's deadline
covers that lookup; a send or cast waits at most `RESOLVE_TIMEOUT` (five
seconds) for it. A failed lookup returns `SendError::Resolve` or
`CallError::Resolve`. Inspect a `NodeDest`, for example one returned in a
`MultiCallOutcome`, with `as_process`, `as_local_name`, `as_name_on_node`,
`as_global`, or `as_via`.

On a distributed VM, a send to a `{Name, Node}` destination or to a pid on
another node goes through distribution, as `erlang:send/2` does; a
deferred reply to a caller on another node does too. A VM without
distribution reaches only its own node: a send to another node's name
returns `NodeDestError::RemoteUnsupported`, and one to another node's pid
`NodeDestError::RemotePidUnsupported`. Calls reach only this node.

A `ProcessHandle` belongs to the VM that created it. DREAM can run several
independent VMs in one program, and they can mint equal pids, so passing a
handle to another VM's `Node` returns
`CallError::Destination(NodeDestError::ForeignProcessHandle { .. })` or the
matching `SendError::Destination` instead of reaching the wrong process.
For the same reason, `ProcessHandle` and `Node` compare and hash by VM as well
as pid, so handles from two VMs with equal pids stay distinct keys:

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
#[allow(clippy::mutable_key_type)] // the hash reads only the VM and pid
let workers: HashSet<ProcessHandle> = HashSet::from([worker.clone()]);
assert!(workers.contains(&worker));
# assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
# Ok(())
# }
```

Clippy's `mutable_key_type` lint fires on such a set because a handle holds
shared VM state, but equality and hashing read only the VM identity and the
pid, so the warning does not apply. A `(Node, Pid)` pair is an equivalent key.

When a protocol hands you a `Pid`, for example in a decoded message, turn it
into a handle for this node:

```rust
# use dreamvm::prelude::*;
# fn example(node: &Node, pid: &Pid) -> Result<(), Box<dyn std::error::Error>> {
let process = node.try_assume_pid_scope(pid)?;
process.send_blocking(atom("hello"))?;
# Ok(())
# }
```

`try_assume_pid_scope` only imports the address; it does not check that the
process is alive. A pid of another node, or of an earlier run of this one,
returns `PidScopeError::NotLocal`. `handle.pid()` returns the pid to send to BEAM
code. It is built from the node's current identity each time, so it stays valid
after the node registers with EPMD.

Inside a process, async and thread contexts take any `Into<ProcessDest>`: a
`ProcessHandle`, a `Pid`, or a registered name as an `Atom` or `&str`. A fiber
takes the equivalent `Into<FiberDest>`.

## Receive with a timeout or without waiting

Every home has the BEAM `receive ... after` shape:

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

`AsyncCtx::recv_timeout` and `ThreadCtx::recv_timeout` return the same
`Result<Delivery<T>, RecvTimeout>`. To drain mail that is already queued
without waiting, `AsyncCtx::try_recv` and `ThreadCtx::try_recv` return
`TryRecvError::Empty` for an empty mailbox and `TryRecvError::Closed` once the
VM has stopped; `Fiber::try_recv` returns `None` when nothing is queued. Use
these to drain existing work, not to busy-poll for future messages.

## Links and monitors

Native processes have ordinary BEAM pids. BEAM code can link to, monitor,
call, and supervise them without a separate Rust protocol.

`ProcessSpec::link_to_parent(handle)` links the new process to `handle` as it
is spawned, and `trap_exit(true)` turns linked exits into `Delivery::Exit`
messages:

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

Without `trap_exit(true)`, an abnormal linked exit stops the process.
Processes that monitor a native process receive the usual `DOWN` when it exits.

Async and thread contexts and fibers link, unlink, monitor, and demonitor at
run time, with the same `ProcessMonitor` and `ProcessEffectError` types.
A typed service's `ServiceContext` monitors and demonitors the same way; its
monitors end when the service exits. A pid on another node works as it does
for a BEAM process when the VM runs distribution: a link carries exits both
ways, a monitor's `DOWN` arrives from that node, and a node that cannot be
reached answers a link with a `noconnection` exit and a monitor with a
`noconnection` `DOWN`.
These methods queue the effect in the same order as the process's messages and
return at once. On every context, `demonitor` follows `erlang:demonitor/1`: a
`DOWN` of a local process the caller has already received stays in its
mailbox, and one still in flight never arrives.

The usual shape monitors, waits for the matching `DOWN`, and demonitors on the
way out:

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

These follow `erlang:link/1`, `unlink/1`, `monitor/2`, and `demonitor/1`:

- Linking a pid that does not exist returns `ProcessEffectError::NoProcess`
  for a process that does not trap exits; a trapping process instead receives
  `{'EXIT', Pid, noproc}`.
- Monitoring a missing pid still returns a `ProcessMonitor`, followed by an
  immediate `DOWN` with reason `noproc`.
- Unlinking an absent link succeeds.
- `demonitor` does not flush a `DOWN` that is already queued.

A fiber has the same operations with the same results: `link(&pid)`,
`monitor(&pid)` returning a `ProcessMonitor`, and timers, all reporting
`ProcessEffectError`. This VM has no distribution, so a pid of
another node returns `ProcessEffectError::RemoteUnsupported`, and every
operation returns `ProcessEffectError::VmStopped` once the VM has stopped.

## Send an exit signal

Async and thread contexts and fibers send `exit/2` with `exit(&pid, reason)`,
where the reason is an `OwnedTerm`, an `Atom`, or text naming an atom:

```rust
# use dreamvm::prelude::*;
# use dreamvm::process::AsyncCtx;
# fn example(ctx: &AsyncCtx, worker: &Pid) -> Result<(), Box<dyn std::error::Error>> {
ctx.exit(worker, "maintenance")?;
# Ok(())
# }
```

The usual rules apply. A process that does not trap exits ignores `normal`
from another process and exits on any other reason. A trapping process receives
`Delivery::Exit`. `kill` cannot be trapped and is observed as `killed`. The
signal travels in the same queue as the sender's messages, so a send followed
by an exit arrives in that order. Success means the signal was queued, not that
the target exited.

## Schedule messages with timers

Async contexts, thread contexts, and fibers share the BEAM timer operations,
backed by the VM's timer wheel. Each arms with the destination, the message,
then the delay:

- `send_after` delivers the bare message after a delay, like
  `erlang:send_after/3`;
- `start_timer` delivers `{timeout, TimerRef, Message}`, like
  `erlang:start_timer/3`;
- `read_timer(&timer)` returns the remaining `Duration`; and
- `cancel_timer(&timer)` removes the timer and returns the time that was left.

Both return `None` once the timer fired or was cancelled. As in OTP, a timer
addressed to a pid is cancelled when that process exits; one addressed to a
registered name is not.

```rust
# use dreamvm::prelude::*;
# use std::time::Duration;
# use dreamvm::process::AsyncCtx;
# fn example(ctx: &AsyncCtx) -> Result<(), Box<dyn std::error::Error>> {
let timer = ctx.start_timer(ctx.self_pid(), atom("sweep"), Duration::from_secs(1))?;
if let Some(left) = ctx.read_timer(&timer)? {
    println!("sweep in {left:?}");
}
ctx.cancel_timer(&timer)?;
# Ok(())
# }
```

On `AsyncCtx` and `ThreadCtx` the arguments are destination, message, then
delay; on `Fiber` they are destination, delay, then message. A read or cancel
returns `None` when the timer already fired, was cancelled, or has no active
entry on this node's timer table. A timer reference carrying a different node
name returns `ProcessEffectError::ForeignTimer`, a handle from another VM
returns `ProcessEffectError::ForeignProcessHandle`, and an OS timer-worker
startup failure returns `ProcessEffectError::TimerWorkerSpawn`. A
registered-name destination is resolved when the timer fires.

For supervision, restart policy, and exit reasons, continue with
[Failures, exits, and cancellation](lifecycle.md).
