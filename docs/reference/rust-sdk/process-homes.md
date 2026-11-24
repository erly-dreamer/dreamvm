# Choose where native Rust runs

A native DREAM process has a pid, a mailbox, links, monitors, an optional
registered name, and an exit reason, exactly like an Erlang process. Its
*process home* decides where the Rust body executes. Changing the home does
not change how other Rust or BEAM processes address it.

A BIF is different. It runs as part of a BEAM function call and belongs to the
calling process. Use a BIF for short caller-owned work; use a process when the
Rust code needs state, a receive loop, independent failure, or supervision.

## Pick the smallest suitable home

| API | Runs on | Choose it when | Main constraint |
| --- | --- | --- | --- |
| `#[bif]` | The calling BEAM process's scheduler | A short operation belongs inside a BEAM module API | It must not block and has no pid of its own |
| `TypedGenServer` | A Tokio task | A long-lived service owns state and handles typed calls, casts, or info messages | Callbacks are synchronous and should stay short |
| `ProcessSpec::async_task` | A Tokio task | A receive loop uses async Rust libraries or I/O | Await async work; do not call blocking `Node` methods |
| `ProcessSpec::thread` | A dedicated OS thread | A library blocks, needs thread affinity, or owns blocking FFI state | Each process takes one `thread_ceiling` permit |
| `ProcessSpec::fiber` | A coroutine stack on a VM scheduler | A receive loop reads best as sequential, blocking-looking code | Only `Fiber` methods yield to the scheduler |

`TypedGenServer` and the `ProcessSpec` homes create ordinary DREAM processes.
They follow BEAM process semantics even in a Rust-only `native-processes`
build. `ProcessSpec::fiber_coroutine` adds a stackless home for a
hand-written `CoreFiberCoroutine` state machine; most code uses `fiber`.

## Start with a typed service for state

`TypedGenServer` is the usual choice for a stateful request/reply service. Each
request type declares its reply type, and the service implements one
`HandleCall<Request>` per accepted request:

```rust
use dreamvm_native::prelude::*;
use std::time::Duration;

#[derive(Debug, PartialEq, Encode, Decode)]
#[term(tuple)]
struct Count {
    value: i64,
}

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(Count)]
struct Increment {
    by: i64,
}

#[derive(Encode, Decode, Request)]
#[reply(Count)]
struct Get;

struct Counter {
    value: i64,
}

impl TypedGenServer for Counter {
    type Calls = calls![Increment, Get];
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Increment> for Counter {
    fn handle_call(
        &mut self,
        request: Increment,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Count, Self> {
        self.value += request.by;
        TypedCallReply::Reply(Count { value: self.value })
    }
}

impl HandleCall<Get> for Counter {
    fn handle_call(&mut self, _: Get, _: &mut ServiceContext<'_>) -> TypedCallReply<Count, Self> {
        TypedCallReply::Reply(Count { value: self.value })
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start_blocking(VmConfig::new())?;
    let counter = vm
        .node()
        .spawn_service_blocking(ServiceSpec::typed(|| Counter { value: 0 }))?;
    let count = counter.call_blocking(Increment { by: 1 }, Duration::from_secs(2))?;
    assert_eq!(count, Count { value: 1 });
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

A BEAM caller uses the same protocol: `gen_server:call(Pid, {increment, 1})`
reaches `HandleCall<Increment>`. `ServiceSpec::typed` takes a factory, so a
supervised restart starts again from fresh state.

Callbacks run synchronously on the service's Tokio task, one at a time. Keep
them short. The reply and action types map onto OTP's `gen_server` returns:

| Rust | OTP return |
| --- | --- |
| `TypedCallReply::Reply(r)` | `{reply, R, State}` |
| `TypedCallReply::ReplyHibernate(r)` | `{reply, R, State, hibernate}` |
| `TypedCallReply::NoReply` | `{noreply, State}`; answer later |
| `TypedCallReply::stop(r, reason)` | `{stop, Reason, R, State}` |
| `TypedCallReply::stop_noreply(reason)` | `{stop, Reason, State}` |
| `TypedAction::Continue` | `{noreply, State}` |
| `TypedAction::Hibernate` | `{noreply, State, hibernate}` |
| `TypedAction::stop(reason)` | `{stop, Reason, State}` |

To answer later without blocking the mailbox, return
`TypedCallReply::defer(async move { ... })`. That releases `&mut self`
immediately so subsequent mailbox messages keep running while the background
future computes and sends the reply (or take the caller's `ReplyTo` manually
with `ServiceContext::take_reply_to` and `Node::reply`).

When a service handler needs to `.await` BEAM calls or async work while keeping
exclusive `&mut self` custody and serializing subsequent mailbox messages until
completion, list its request types with `async_calls![...]` and implement
`AsyncHandleCall<Req>`:

```rust
use dreamvm_native::prelude::*;

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(i64)]
struct FetchAdjusted {
    delta: i64,
}

struct Ledger {
    balance: i64,
}

impl TypedGenServer for Ledger {
    type Calls = async_calls![FetchAdjusted];
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl AsyncHandleCall<FetchAdjusted> for Ledger {
    async fn handle_call(
        &mut self,
        req: FetchAdjusted,
        cx: &mut SerializedServiceContext<'_>,
    ) -> TypedCallReply<i64, Self> {
        let abs_delta: i64 = cx
            .apply_typed_caught(&mfa!("erlang", "abs", 1), (req.delta,))
            .await
            .unwrap_or(req.delta);
        self.balance += abs_delta;
        TypedCallReply::Reply(self.balance)
    }
}
# fn main() {}
```

Callbacks act as the service process through their `ServiceContext`: `send`
and `send_self` deliver messages, `send_after`, `start_timer`, and
`cancel_timer` follow `erlang:send_after/3`, `start_timer/3`, and
`cancel_timer/1`, and `monitor`/`demonitor` watch another process. A timer
that fires reaches `handle_info` like any other plain message:

```rust
# use std::time::Duration;
# use dreamvm_native::prelude::*;
#[derive(Decode, Encode)]
#[term(tuple)]
struct Tick;

#[derive(Decode, Encode)]
#[term(tuple)]
struct Start;

struct Heartbeat {
    beats: u64,
}

impl TypedGenServer for Heartbeat {
    type Calls = NoMessage;
    type Cast = Start;
    type Info = Tick;

    fn handle_cast(&mut self, _: Start, context: &mut ServiceContext<'_>) -> TypedAction<Self> {
        let me = context.self_pid();
        let _ = context.send_after(me, Tick, Duration::from_secs(1));
        TypedAction::Continue
    }

    fn handle_info(&mut self, _: Tick, context: &mut ServiceContext<'_>) -> TypedAction<Self> {
        self.beats += 1;
        let me = context.self_pid();
        let _ = context.send_after(me, Tick, Duration::from_secs(1));
        TypedAction::Continue
    }
}
# fn main() -> Result<(), Box<dyn std::error::Error>> {
# let vm = Vm::start_blocking(VmConfig::new())?;
# let beat = vm.node().spawn_service_blocking(ServiceSpec::typed(|| Heartbeat { beats: 0 }))?;
# beat.cast_blocking(Start)?;
# assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
# Ok(())
# }
```

An async factory can make a typed call with `ServiceInitContext::call`. The
service is not running yet, so that call comes from a helper process rather
than the service's own pid.

A call that matches none of the listed request types stops the service with
`{bad_call, Request}`, as an Erlang `gen_server` without a matching clause
crashes. A cast or info message that does not decode as the declared `Cast` or
`Info` type is dropped. `terminate` runs when a callback stops the service or
`sys:terminate/2` does. An exit signal, such as a supervisor's `shutdown`, a
`kill`, or the VM shutting the service down, ends it without `terminate`, as it
ends an Erlang `gen_server` that does not trap exits.

A service whose working state is large while it waits can implement
`TypedHibernate` and start with `ServiceSpec::hibernating_typed`. It swaps the
state for a smaller dormant form on `ReplyHibernate`, on `Hibernate`, or after
`HibernateAfter::After(idle)` without messages, then resumes it before the next
message.

`ServiceSpec::typed_async` builds the state in an async factory that borrows a
`ServiceInitContext`, so initialization can await I/O before the service is
ready. The spawn call returns after the factory returns its state; a factory
that fails or panics returns `SpawnError::InitFailed` or
`SpawnError::FactoryPanicked` to the spawner.

Typed services answer `sys` as an OTP `gen_server` does. `sys:suspend/1`
holds ordinary messages until `sys:resume/1`, which handles them in arrival
order; `sys:terminate/2` replies `ok`, runs `terminate`, and exits. The callback
module `sys:get_status/1` reports is `dreamvm_native_service`, and the Rust
state shows as `'$opaque'`, which is also what `sys:get_state/1` returns.
`sys:replace_state/2` fails, because a BEAM fun cannot rebuild Rust state, and
`sys` debug requests answer `unknown_debug`.

Use the raw `gen_server` API in `dreamvm_native::process::raw` instead when
callbacks should see arbitrary Erlang terms rather than typed values. It
implements OTP's callback, timeout, `{continue, Term}`, and `sys` message
contract and starts through `ServiceSpec::gen_server`. Raw services also run
in a Rust-only `native-processes` VM; there, preparing a `#[import(process)]`
call returns `ImportError::Unavailable`.

## Use an async process for async Rust

`ProcessSpec::async_task` runs an async receive loop:

```rust
use dreamvm_native::prelude::*;
use std::time::Duration;

#[derive(Encode, Decode)]
#[term(tuple)]
struct Job {
    id: u64,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start_blocking(VmConfig::new())?;
    let spec = ProcessSpec::async_task(|mut ctx| async move {
        while let Some(delivery) = ctx.recv::<Job>().await {
            if let Delivery::Info(job) = delivery {
                tokio::time::sleep(Duration::from_millis(10)).await;
                println!("finished job {}", job.id);
            }
        }
        Ok(())
    })
    .registered(atom("jobs"));

    let worker = vm.node().spawn_process_blocking(spec)?;
    worker.send_blocking(Job { id: 7 })?;
    # let _ = vm.stop_blocking();
    Ok(())
}
```

Waiting for mail is an ordinary await, and the body can use Tokio timers, I/O,
and other async libraries. `AsyncCtx::recv` returns `None` once the process is
being torn down; `recv_timeout` returns `RecvTimeout` at its deadline, and
`try_recv` returns `TryRecvError::Empty` instead of waiting. Mail that is not
received stays in the mailbox, where BEAM introspection sees it.

The context also sends (`send`), calls typed services under this process's pid
(`call`), replies to a `Delivery::Call` (`reply`), links, monitors, sends exit
signals, and arms timers. Do not call a `*_blocking` `Node` method from the
body; use its async sibling.

With the `beam` feature, `ctx.apply(module, function, &args).await` calls
`module:function(Args)` as `erlang:apply/3` would (a loaded or BIF export, or a
module autoloaded from the code path) under this process's pid, mailbox, and process
dictionary, then resumes the Rust body with the decoded result. An uncaught
BEAM exception from `apply` ends the process. `apply_caught` returns it as
`EvalError::Raised { class, reason }` instead. A runtime without BEAM
execution returns `EvalError::Unavailable`.

If the body initializes before its first receive, call `ctx.ready()` once
initialization succeeds. Otherwise the first `recv`, `sleep`, `call`, or
`apply` acknowledges readiness. The spawn call waits for that acknowledgement
for the spec's `init_timeout` (five seconds by default). A body that returns
`Err` first fails the spawn with `SpawnError::InitFailed`; one that never
acknowledges fails with `SpawnError::InitTimeout`.

Each `Vm` owns a Tokio runtime by default. An `async_task` body is polled on
a DREAM scheduler inside that runtime's context, so `tokio::time`,
`tokio::net`, and `tokio::spawn` work in it, and their wakeups schedule the
process again. `ProcessSpec::thread` bodies also run inside the context. A
Tokio application can lend its own with `VmConfig::tokio_handle` and must keep
that runtime alive and driven, for example a multi-thread runtime, until the
VM stops.

## Use a bounded thread for blocking work

`ProcessSpec::thread` gives a blocking integration its own OS thread:

```rust
use dreamvm_native::prelude::*;
use std::time::Duration;

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(String)]
struct Lookup {
    key: String,
}

fn blocking_lookup(key: &str) -> String {
    std::thread::sleep(Duration::from_millis(20));
    key.to_uppercase()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start_blocking(VmConfig::new().thread_ceiling(4))?;
    let spec = ProcessSpec::thread(|mut ctx| {
        ctx.ready();
        while let Some(delivery) = ctx.recv::<Lookup>() {
            if let Delivery::Call { msg, from } = delivery {
                let _ = ctx.reply(from, blocking_lookup(&msg.key));
            }
        }
        Ok(())
    });

    let worker = vm.node().spawn_process_blocking(spec)?;
    let value = worker.call_blocking(Lookup { key: "a".into() }, Duration::from_secs(2))?;
    assert_eq!(value, "A");
    # let _ = vm.stop_blocking();
    Ok(())
}
```

`ThreadCtx` has the same operations as `AsyncCtx` in blocking form, without
`.await`: blocking blocks only this process's thread. It has no BEAM `apply`;
use an async or fiber process when Rust must enter BEAM code under its own pid.
Blocking `Node` methods are fine on this thread.

Each live thread process takes one permit from `VmConfig::thread_ceiling`.
Past the ceiling, a spawn returns `SpawnError::ThreadPoolSaturated { ceiling }`
at once. DREAM does not queue the spawn or start an unbounded extra thread.

## Use a fiber for scheduler-coupled control flow

`ProcessSpec::fiber` runs a sequential body on a VM-owned coroutine stack:

```rust
use dreamvm_native::prelude::*;
use std::time::Duration;

#[derive(Encode, Decode)]
enum Command {
    Tick,
    Stop,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start_blocking(VmConfig::new())?;
    let spec = ProcessSpec::fiber(|fiber| loop {
        match fiber.recv::<Command>() {
            Delivery::Info(Command::Stop) => return Ok(()),
            Delivery::Info(Command::Tick) => fiber.sleep(Duration::from_millis(5)),
            _ => {}
        }
    })
    .stack_size(128 * 1024);

    let worker = vm.node().spawn_process_blocking(spec)?;
    worker.send_blocking(Command::Tick)?;
    worker.send_blocking(Command::Stop)?;
    # let _ = vm.stop_blocking();
    Ok(())
}
```

`Command::Tick` travels as the atom `tick`. `Fiber` methods such as `recv`,
`recv_timeout`, `sleep`, `send`, `call`, and `apply` park the coroutine so the
scheduler runs other processes meanwhile. Ordinary blocking I/O,
`std::thread::sleep`, and blocking FFI do not cooperate: they block the
scheduler thread and every process queued on it. Put blocking work in a thread
process and async work in an async process.

A fiber reports call failures as `FiberCallError`, send failures as
`FiberSendError`, link, monitor, exit, and timer failures as
`ProcessEffectError`, as async and thread processes do, and BEAM apply
failures as `FiberApplyError`. `Fiber::eval` runs an isolated BEAM call with its own
process and deadline. The fiber is ready, for the spawn's initialization wait,
at its first receive, sleep, call, or apply.

A fiber stays on the scheduler thread that first runs it. Its stack is fixed;
the default is `DEFAULT_STACK_BYTES` (1 MiB). Size it for recursion and large
frames, including values kept on the stack across a wait.

## Borrow a process from the calling task

`Node::with_process` creates one real process, runs an async body as that
process on the caller's own task, and retires the process when the body
returns. The body gets an `AsyncCtx`, so it can do everything an `async_task`
body can, and because the caller's task polls it, it may borrow local and
non-`Send` values:

```rust
use dreamvm_native::prelude::*;
use std::time::Duration;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start(VmConfig::new()).await?;
    let echo = vm.node().spawn_process(ProcessSpec::thread(|mut ctx| {
        while let Some(Delivery::Info((sender, text))) = ctx.recv::<(Pid, String)>() {
            let _ = ctx.send(sender, text);
        }
        Ok(())
    })).await?;
    let reply = vm.node()
        .with_process(async |ctx| -> Result<String, Box<dyn std::error::Error>> {
            let me = ctx.self_pid();
            ctx.send(&echo, (me, "ping".to_owned())).await?;
            let Delivery::Info(text) = ctx.recv_timeout::<String>(Duration::from_secs(1)).await?
            else {
                return Err("expected the echo".into());
            };
            Ok(text)
        })
        .await??;
    assert_eq!(reply, "ping");
    # let _ = vm.stop().await;
    Ok(())
}
```

The process has its own pid, mailbox, and process dictionary for the body's
duration. `pdict_put` and `pdict_get` use the same dictionary that `apply`
code reads with `get/1`, and `call` makes a typed `gen_server` call from that
pid. The process exits `normal` when the body returns. When the body panics,
or the `with_process` future is dropped before the body returns, the process
is killed, so links and monitors see `killed`. An exit signal that ends the
process first drops the body and returns `ProcessScopeError::Closed`; a panic
returns `ProcessScopeError::Panicked`.

## Keep caller-owned work in a BIF

`#[bif]` exposes a Rust function through a BEAM module. It runs inside the
calling BEAM process, charges that process's reductions, and fails with that
process's exception. It does not create another process, and its body must not
wait: no blocking I/O, locks held across slow work, or `Handle::block_on`.
BIF authoring requires the `beam` feature. See
[Native functions](native-functions.md) for the callback contract.

## Process contracts shared by every home

Async, thread, fiber, and typed-service processes share the same VM-visible
identity and lifecycle:

- messages are ordinary terms in one mailbox;
- links, monitors, registered names, timers, and supervision work across
  homes;
- a body's return value, a stop action, a panic, a link, or VM shutdown decides
  the exit reason. A body returning `Ok(())` exits `normal`, `Err(FiberExit)`
  exits with its reason, and a panic exits with `{rust_panic, Message}`;
- dropping a `ProcessHandle` does not stop the process;
- `ProcessHandle::wait` observes the exit reason without owning the process;
- a call deadline ends the caller's wait, not the target process.

The receive-loop contexts link, unlink, monitor (returning a
`ProcessMonitor`), send exit signals, and arm `send_after`/`start_timer`
timers. Their deliveries keep BEAM behavior, such as an immediate
`{'DOWN', Ref, process, Pid, noproc}` for a monitor on a process that is
already gone. `trap_exit(true)` on a spec turns linked exits into
`Delivery::Exit` messages for every home, from the body's first instruction. A
registered name on a spec also resolves before the body starts.
On a VM that owns the OS signals, an async, thread, or fiber context's
`trap_signal(signal)` delivers each occurrence as `Delivery::Signal` until the
process exits.

Bodies must respond to teardown. Async and thread receives return `None` once
the process is being removed. DREAM cannot interrupt a thread blocked in
arbitrary Rust or FFI code.

[Messaging](messaging.md), [Failures and cancellation](lifecycle.md), and the
[Rust process cookbook](../../guides/cookbook.md) cover these contracts.

## Supervise long-lived processes

A Rust supervisor can own any home. `Child::process` takes a factory because
every restart needs a fresh spec and a fresh body:

```rust
use dreamvm_native::prelude::*;
use dreamvm_native::process::{Child, RestartType, SupervisorSpec};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start_blocking(VmConfig::new())?;
    let child = Child::process(atom("worker"), || {
        ProcessSpec::thread(|mut ctx| {
            ctx.ready();
            while ctx.recv::<OwnedTerm>().is_some() {}
            Ok(())
        })
        .registered(atom("worker"))
    })
    .restart(RestartType::Transient);

    let supervisor =
        vm.node().spawn_supervisor_blocking(SupervisorSpec::new().child(child))?;
    # let _ = (supervisor, vm.stop_blocking());
    Ok(())
}
```

The returned `SupervisorHandle` adds dynamic child operations to the ordinary
process-handle methods. Start-up completes after each initial child
acknowledges initialization; if one fails, the children already started are
stopped and the start returns `SpecError::InitialChild`. The
[supervision guide](../../guides/supervision.md) covers strategies and restart
limits.

Measure the real workload before moving a hot path between homes. See
[Performance at the Rust and BEAM boundary](performance.md).
