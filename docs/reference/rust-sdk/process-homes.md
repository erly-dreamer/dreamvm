# Choose where native Rust runs

A Rust process has a BEAM process identifier (pid), a mailbox, and an exit
reason. Its *home* determines which thread runs the Rust code and what happens
to that thread while the process waits.

- [Compare the waiting mechanisms](#process-homes-and-waiting-mechanisms) or [implement a typed service](#typed-services-typedgenserver-and-asynchandlecall).
- [Await I/O](#async-receive-loops-processspecasync_task), [run blocking code](#bounded-os-threads-processspecthread), or [park a fiber](#cooperative-scheduler-fibers-processspecfiber).
- [Borrow a mailbox on the caller's task](#borrow-a-process-on-the-callers-task-nodewith_process).
- [Work inside a BEAM call](#native-functions-bif-and-call-scoped-values) or [suspend and resume on the caller's pid](#same-pid-reentrant-bif-homes-bifasyncctx-biffiberctx-bifthreadctx).
- [Handle exit, shutdown, and supervision](#shared-lifecycle-scheduler-safety-and-supervision).

Follow the [process homes guide](../../guides/actors/04-process-homes.md) to choose a
home for your service, or compare the implementations in the
[Rust process homes example](../../../examples/03-rust-process-homes/).

## Process homes and waiting mechanisms

| Context | Runs on | How it waits | Continues Rust stack/body after wait? | Main constraint |
| --- | --- | --- | --- | --- |
| `#[bif]` | Calling BEAM process's scheduler (or dirty pool when `schedule` is set) | Does not wait on normal scheduler | Not applicable | No own pid or mailbox; normal BIFs must never block |
| Reentrant `#[bif]` (`BifAsyncCtx`, `BifFiberCtx`, `BifThreadCtx`) | Calling `Pid`'s scheduler shard (`Async` / `Fiber`) or bounded OS thread (`Thread`) | `.await` / `sleep` / `apply` / `call` on `Bif*Ctx` | Yes | Shares caller `Pid`, pdict, and `64`-frame stack; no `recv` or `try_recv` |
| `TypedGenServer` | Service process on a DREAM scheduler (Tokio used only for `AsyncHandleCall` / `defer`) | `AsyncHandleCall` (`.await`), `TypedCallReply::defer`, or `TypedCallReply::import` | Yes | Synchronous `HandleCall` callbacks run on the VM scheduler and must stay short |
| `ProcessSpec::async_task` | Future polled on a DREAM scheduler thread; Tokio supplies only the timer and I/O context | `.await` (`AsyncCtx` and Tokio I/O); an `.await` that waits frees the scheduler thread, while an already-ready one continues without yielding | Yes | Never block inside a poll step (it stalls the DREAM scheduler); do not call `*_blocking` `Node` methods directly |
| `ProcessSpec::thread` | Dedicated OS thread | Blocking `ThreadCtx`, `Node::*_blocking`, and OS/FFI calls | Yes | Consumes one `VmConfig::thread_ceiling` permit |
| `ProcessSpec::fiber` | Coroutine stack on a VM scheduler (`fiber` feature) | `Fiber` methods (`recv`, `call`, `sleep`, `apply`) | Yes | Only `Fiber` methods park; OS blocking stalls the scheduler |
| Off-VM `Node` caller | Host Tokio task or OS thread | Async `.await` or `*_blocking` `Node` methods | Yes | Non-owning route; returns `VmStopped` after shutdown |

`TypedGenServer`, `ProcessSpec::async_task` (`AsyncProcessSpec`), and
`ProcessSpec::thread` (`ThreadProcessSpec`) are included in both Rust-only
`actors` builds and `full` BEAM builds. `ProcessSpec::fiber` (`FiberProcessSpec`)
requires the `fiber` Cargo feature (included in `full`, or
`features = ["actors", "fiber"]`).

## Typed services (`TypedGenServer` and `AsyncHandleCall`)

Implement `TypedGenServer` with `type Calls = calls![...]` and one
`HandleCall<Req>` per synchronous request type, then pass a factory to
`ServiceSpec::typed` (so supervised restarts construct fresh state) or pass a
single-run instance to `Node::spawn_service_once`. For a complete walkthrough,
see [Getting started](../../guides/start/02-start-from-rust.md).

Callback return types map directly onto OTP `gen_server` shapes:

| Rust return | OTP equivalent |
| --- | --- |
| `TypedCallReply::Reply(r)` | `{reply, R, State}` |
| `TypedCallReply::ReplyHibernate(r)` | `{reply, R, State, hibernate}` |
| `TypedCallReply::ReplyTimeout { reply, after }` | `{reply, Reply, State, Timeout}` |
| `TypedCallReply::NoReply` | `{noreply, State}` (reply later via `ReplyTo`) |
| `TypedCallReply::NoReplyTimeout { after }` | `{noreply, State, Timeout}` |
| `TypedCallReply::defer(future)` | Releases `&mut self` immediately so later mailbox turns proceed while `future` computes the reply |
| `TypedCallReply::import(import, resume)` | Runs a `ProcessImport` under the service's pid while queueing other mailbox messages |
| `TypedCallReply::stop(r, reason)` | `{stop, Reason, R, State}` |
| `TypedCallReply::stop_noreply(reason)` | `{stop, Reason, State}` |
| `TypedAction::Continue` | `{noreply, State}` |
| `TypedAction::Hibernate` | `{noreply, State, hibernate}` |
| `TypedAction::Timeout { after }` | `{noreply, State, Timeout}` |
| `TypedAction::import(import, resume)` | Runs a `ProcessImport` under the service's pid from `handle_cast` / `handle_info` |
| `TypedAction::stop(reason)` | `{stop, Reason, State}` |

When a handler must `.await` BEAM calls or async I/O while holding exclusive
`&mut self` custody and serializing subsequent mailbox messages, declare
`type Calls = async_calls![...]` and implement `AsyncHandleCall<Req>`:

```rust
use dreamvm::prelude::*;

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(Result<i64, String>)]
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
    ) -> TypedCallReply<Result<i64, String>, Self> {
        let abs_delta: i64 = match cx
            .apply_mfa_caught(&mfa!("erlang", "abs", 1), (req.delta,))
            .await
        {
            Ok(value) => value,
            Err(error) => return TypedCallReply::Reply(Err(error.to_string())),
        };
        self.balance = self.balance.saturating_add(abs_delta);
        TypedCallReply::Reply(Ok(self.balance))
    }
}
# fn main() {}
```

`ServiceContext` acts under the service's own pid for `send`, `send_self`,
`send_after`, `start_timer`, `cancel_timer`, `monitor`, `demonitor`, and
`resource_owner()`:

```rust
# use std::time::Duration;
# use dreamvm::prelude::*;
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
        let me = context.pid();
        let _ = context.send_after(me, Tick, Duration::from_secs(1));
        TypedAction::Continue
    }

    fn handle_info(&mut self, _: Tick, context: &mut ServiceContext<'_>) -> TypedAction<Self> {
        self.beats += 1;
        let me = context.pid();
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

Additional service contracts:

- **Async initialization (`ServiceSpec::typed_async`):** owns a
  `ServiceInitContext` (`ServiceInitContext::call` runs from a temporary helper
  before the service PID is live). Configure a deadline with
  `ServiceSpec::builder_async(init).init_timeout(timeout).build()`. After
  initialization ends, retained contexts report `InitExpired`. A resource
  owner cloned during startup stays valid while the service lives. Failed
  starts revoke the owner and notify its resources.
- **Dormant compaction (`TypedHibernate`):** started with
  `ServiceSpec::builder(factory).hibernate(after).build()`, swaps working state for a compact dormant
  representation on `ReplyHibernate`, `Hibernate`, or after
  `HibernateAfter::After(idle)`, resuming before the next message.
- **Unmatched messages and `terminate`:** an unrecognized `$gen_call` exits
  with `{bad_call, Request}` and runs `terminate`; a `$gen_cast` whose payload
  does not decode as `Cast` falls through to `handle_info` as the complete
  `{'$gen_cast', Msg}` envelope, and any message that still does not decode as
  `Info` is dropped; external `shutdown`, `kill`, or VM teardown stops an
  untrapped service without `terminate`.
- **OTP `sys` and `raw::GenServer`:** typed services answer `sys:suspend/1`,
  `sys:resume/1`, `sys:get_status/1` (`dreamvm_native_service`, `'$opaque'`),
  and `sys:terminate/2`. When callbacks need untyped `EtfTerm` protocols or
  `{continue, Term}`, implement `dreamvm::process::raw::GenServer` via
  `ServiceSpec::gen_server`.

## Async receive loops (`ProcessSpec::async_task`)

`ProcessSpec::async_task` runs an async receive loop as a future that a DREAM
scheduler thread polls. The poll runs inside the VM's owned (or
`VmConfig::tokio_handle`-lent) Tokio runtime context, so Tokio timers and I/O
work, but Tokio does not schedule the process. Blocking inside a poll step
stalls that DREAM scheduler thread:

```rust
use dreamvm::prelude::*;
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

- `AsyncCtx` provides `recv`, `recv_timeout`, `try_recv`, `send`, `call`,
  `reply`, links, monitors, exit signals, timers, `pdict_get` / `pdict_put`,
  and `resource_owner()`.
- With `beam-core` (or `full`), `ctx.apply(module, function, &args).await` and
  `ctx.apply_caught(...)` execute BEAM exports under this process's own pid,
  mailbox, and process dictionary.
- Call `ctx.ready()` after async setup if initialization precedes the first
  `recv`, `sleep`, `call`, or `apply`; otherwise `init_timeout` (default 5s)
  governs startup acknowledgement (`SpawnError::{InitFailed, InitTimeout}`).

## Bounded OS threads (`ProcessSpec::thread`)

`ProcessSpec::thread` dedicates one OS thread to synchronous or thread-affine
work under `VmConfig::thread_ceiling`:

```rust
use dreamvm::prelude::*;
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

`ThreadCtx` mirrors `AsyncCtx` synchronously without `.await` (permitting
`Node::*_blocking` calls), and when `beam-core` (or `full`) is enabled,
`ctx.apply(module, function, &args)` and `ctx.apply_caught(...)` execute BEAM
exports under the thread process's own pid, mailbox, and process dictionary.
Exceeding an explicit `thread_ceiling` rejects spawns immediately with
`SpawnError::ThreadPoolSaturated { ceiling }`.

## Cooperative scheduler fibers (`ProcessSpec::fiber`)

`ProcessSpec::fiber` (gated on the `fiber` feature) runs sequential Rust code
on a fixed-size coroutine stack (`DEFAULT_STACK_BYTES` = 1 MiB, configurable
via `.stack_size(...)`) pinned to its initial VM scheduler thread:

```rust
use std::time::Duration;
use dreamvm::prelude::*;
use dreamvm::process::FiberProcessSpec;

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(i64)]
struct Price {
    sku: i64,
}

fn price_checker() -> FiberProcessSpec {
    ProcessSpec::fiber(|fiber| loop {
        match fiber.recv::<i64>() {
            Delivery::Info(sku) => {
                let price = fiber
                    .call("prices", Price { sku }, Duration::from_millis(500))
                    .map_err(|_| ProcessExit::stop("price_unavailable"))?;
                println!("{sku} costs {price}");
            }
            Delivery::Exit { .. } => return Ok(()),
            _ => {}
        }
    })
    .stack_size(128 * 1024)
    .trap_exit(true)
}
# let _ = price_checker;
```

- `Fiber` exposes `recv`, `recv_timeout`, `try_recv`, `sleep`, `pid`,
  `register`, `send` (`FiberSendError`), `cast`, `call` (`FiberCallError`),
  `reply`, links, exits, monitors, and timers (`ProcessEffectError`), plus
  same-pid `apply` / `apply_caught` and isolated `eval` / `eval_mfa`
  (`FiberApplyError`, reporting `BeamUnavailable` without `beam-core`).
- Treat every `Fiber` method as a cooperative scheduling yield point. Never
  invoke blocking OS I/O, `std::thread::sleep`, `Node::*_blocking`, or
  condition variables on a fiber, and never move or poll a fiber across
  threads.

## Borrow a process on the caller's task (`Node::with_process`)

`Node::with_process` attaches a temporary `Pid`, mailbox, and process
dictionary (`pdict_get` / `pdict_put`) to the caller's own async task so the
closure can borrow local and non-`Send` state, exiting `normal` on return:

```rust
use dreamvm::prelude::*;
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
            let me = ctx.pid();
            ctx.send(&echo, (me, "ping".to_owned()))?;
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

Dropping the `with_process` future early or panicking kills the temporary
process (`killed`), reporting external termination as
`ProcessScopeError::Closed` and panics as `ProcessScopeError::Panicked`.

## Native functions (`#[bif]`) and call-scoped values

Unlike process homes, a `#[bif]` runs inside its BEAM caller without a separate
pid or mailbox:

```rust
use dreamvm::bif::{BifEnv, BifErr, BifRet, BifVal, bif};

#[bif(raw, module = "demo", arity = 1)]
fn double<'call>(
    env: &mut BifEnv<'_, 'call>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(n) = args[0].as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    match env.encode(&(i128::from(n) * 2)) {
        Ok(doubled) => BifRet::ok(doubled),
        Err(_) => BifRet::err(BifErr::SystemLimit),
    }
}
```

`BifEnv` lends access to the caller's heap, resources, and VM extensions for
the duration of the call. A raw callback can inspect and build terms. When bounded CPU or I/O work must leave the
normal scheduler without owning a mailbox, use
`#[bif(..., schedule = "dirty_cpu" | "dirty_io")]` with owned parameter
types; when BEAM-called Rust code must suspend, call back into BEAM on the
caller's own `Pid`, or call services via `$gen_call`, use a reentrant
`#[bif]` function with `BifAsyncCtx`, `BifFiberCtx`, or `BifThreadCtx`
below. See [Write Rust functions that BEAM code can call](native-functions.md).

Across any suspension or thread boundary, retain decoded Rust types or
`OwnedTerm` rather than call-scoped `BifVal<'call>` handles.

## Same-pid reentrant BIF homes (`BifAsyncCtx`, `BifFiberCtx`, `BifThreadCtx`)

A reentrant `#[bif]` function executes on the calling BEAM process's own
`Pid` without creating a separate actor or draining the caller's mailbox. Take
one of three lifetime-branded contexts from `dreamvm::bif` as the first
parameter:

| Attribute | Context | Auto-traits | Execution home and timer model |
| --- | --- | --- | --- |
| `#[bif] async fn` | `BifAsyncCtx<'inv>` | `Send + !Sync + !Clone + !Copy` | Polled on the caller's scheduler shard using the shard's local timer wheel; enters the VM's Tokio runtime (when configured) so Tokio futures also work |
| `#[bif(schedule = "fiber")] fn` (`fiber` feature) | `BifFiberCtx<'inv>` | `!Send + !Sync + !Clone + !Copy` | Runs on a scheduler-pinned `1 MiB` (`DEFAULT_STACK_BYTES`) coroutine stack; `sleep` parks on the shard's local timer wheel (real-time wall clock on multi-scheduler `Vm`, deterministic virtual time on single-scheduler `VmIsolate` and `ScriptSandbox`, where the evaluation loop can advance virtual time directly to the next deadline) |
| `#[bif(schedule = "thread")] fn` | `BifThreadCtx<'inv>` | `!Send + !Sync + !Clone + !Copy` | Runs on a dedicated OS worker thread guarded by `VmConfig::thread_ceiling`; `sleep` waits on a cancellable condvar and returns `Err(BifCallError::Cancelled)` on exit, `erlang:hibernate/3`, or VM stop |

All three contexts are invariant in `'inv` so they cannot be escaped or unified
with `'static`, and they share the same capability surface (`pid()`,
`is_cancelled()`, `resource_owner()`, `apply`, `apply_caught`,
`apply_mfa_caught`, `call_fun`, `call_fun_caught`, `call`, `send`, `sleep`,
`pdict_get`, `pdict_put`, and `#[import(process)]` wrappers):

- **Caller identity and mailbox preservation:** Reentrant BIFs share `self()`
  and the process dictionary (`pdict_get` / `pdict_put`) with the calling BEAM
  process. `recv()` and `try_recv()` are intentionally absent so unread mailbox
  messages and any active BEAM `receive` scan cursor remain untouched across
  `apply`, `call`, and `sleep`.
- **Request deadlines and replies (`$gen_call`):** `cx.call(dest, req,
  timeout)` uses an alias-tagged `$gen_call` (`[alias | Ref]` and `{Ref,
  Reply}`) with post-timeout drain, leaving unrelated mailbox messages intact.
  `Duration::MAX` waits without a timer; finite durations round up to
  milliseconds. The timeout starts when `call` starts, and a call that expires
  before the scheduler sends it is never sent. In virtual time the timeout
  starts when the scheduler sends the request, so a slow host never times a
  simulated call out. Timeouts surface as `CallError::Timeout`
  (`exit:timeout`), self-calls as `CallError::CallingSelf`
  (`exit:calling_self`), and target exits as `CallError::ServerDown(reason)`
  (`exit:Reason`).
- **`resource_owner()` `Pid`-exit lifetime:** `cx.resource_owner()` borrows the
  calling `Pid`'s `ResourceOwner` for `Resource::new_owned`. `OnOwnerDown`
  hooks fire when that `Pid` exits (or on forced VM teardown), never when the
  reentrant BIF returns.
- **Exception propagation (`BifCallError::Raised`):** Returning `Result<T,
  BifCallError>` preserves caught BEAM exceptions (`BeamRaised`) with their
  original `(class, reason, stacktrace)` so `?` runs Rust destructors and
  re-raises verbatim into the outer BEAM caller.
- **Depth limit:** Nested `BEAM -> reentrant BIF
  -> BEAM` calls on a single `Pid` are bounded at `64` active frames. A 65th
  nested entry is rejected before argument decoding with `error:system_limit`.
- **Thread pool saturation:** `schedule = "thread"` reserves a permit from
  `VmConfig::thread_ceiling` (or the isolate thread pool) non-blockingly at
  admission; if all permits are held, the call raises `error:system_limit`
  immediately.
- **Hibernation:** `erlang:hibernate/0` preserves parked Rust caller frames and
  resumes up the stack when woken. `erlang:hibernate/3` validates its third
  argument up to `256` cons cells (`error:badarg` if a non-list tail is reached
  before `256` cons cells, `error:system_limit` if `256` cons cells are
  exceeded even when followed by a non-list tail), cancels and drops all parked
  Rust frames (releasing fiber stack quota and signalling `Thread` workers to
  exit and release permits), compacts the heap, and wakes into the target MFA.

## Shared lifecycle, scheduler safety, and supervision

Across async, thread, fiber, and service homes:

- Returning `Ok(())` exits `normal`, `Err(ProcessExit)` exits with its atom
  reason, and an unwinding panic exits with `{rust_panic, Message}`.
- Dropping `ProcessHandle` never stops the process; `ProcessHandle::wait`
  observes exit without taking ownership, and call timeouts retire only the
  caller's wait.
- `Vm::stop` / `Vm::stop_blocking` (`ShutdownOutcome`) has one budget,
  `VmConfig::drain_timeout`, for supervisor and application shutdown and for
  the remaining processes to exit. `VmIsolate::shutdown(timeout)`
  (`VmIsolateShutdownOutcome`) likewise takes one. When the budget runs out,
  the stop kills what is left and returns `TimedOut`.
- Stop hooks, resource cleanup, and scheduler joins always run, even after the
  budget. So does the join of every `thread` home: a stop waits for a thread
  body to return, so give a blocking body a way out, such as a channel that
  closes. Only a `schedule = "thread"` BIF still blocked at the deadline is
  left behind; it releases its thread-pool permit once its body finishes.
- On a VM with `VmConfig::os_signals(true)`, `trap_signal(signal)` delivers
  `Delivery::Signal` until process exit.
- Keep normal BIFs and `HandleCall` turns short, never block OS threads inside
  `async_task` or `fiber` homes, and prefer async `Node` methods from Tokio
  tasks.

Any process home can be supervised under `SupervisorSpec` (`Child::service`,
`Child::process`, `Child::supervisor`). For exact supervisor startup, restart
intensity, shutdown policies, and error contracts, see
[Failures, exits, and cancellation](lifecycle.md#links-monitors-and-supervisors)
and the [supervision guide](../../guides/actors/03-supervision-and-failure.md). For mailbox recipes,
see the [messaging guide](../../guides/actors/01-why-processes-and-first-actor.md).
