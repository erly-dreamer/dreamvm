# Messaging

Every interaction between a Rust actor and the rest of a DREAM node travels
through a process mailbox. This guide covers the three standard message shapes,
typed receive loops with `Delivery<T>`, registered-name addressing, and three
practical mailbox patterns: phase-transition stashing, bounded mailbox draining,
and deferred `ReplyTo` responses.

## Three message shapes

DREAM uses OTP's standard `gen_server` message envelopes so Rust actors and
Elixir, Erlang, or Gleam processes communicate without adapters:

- **Call (`{'$gen_call', From, Msg}`):** a synchronous request that waits up to
  an explicit `Duration` timeout for a typed reply.
- **Cast (`{'$gen_cast', Msg}`):** an asynchronous fire-and-forget update.
  Success means the send completed, not that the message reached a running
  mailbox: a destination that is gone drops it, as `!` does.
- **Info (`Msg`):** a plain term sent with no wrapper envelope (used for timers,
  system notices, and raw `!` / `send` messages).

## Calls, casts, and info sends

A call pairs a `Request` type with a `Duration` deadline:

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

fn call_worker(worker: &ProcessHandle) -> Result<(), Box<dyn std::error::Error>> {
    let answer = worker.call_blocking(Add { left: 20, right: 22 }, Duration::from_secs(2))?;
    assert_eq!(answer, 42);
    Ok(())
}
```

In a `ProcessSpec` receive loop, a call arrives as `Delivery::Call { msg, from }`.
Calling `ctx.reply(from, value)` consumes the single-use `ReplyTo` token so a
handler cannot reply twice:

```rust
# use dreamvm::prelude::*;
# #[derive(Clone, Decode, Encode, Request)]
# #[term(tuple)]
# #[reply(i64)]
# struct Add { left: i64, right: i64 }
let spec = ProcessSpec::async_task(move |mut ctx| async move {
    ctx.ready();
    while let Some(delivery) = ctx.recv::<Add>().await {
        if let Delivery::Call { msg, from } = delivery {
            let _ = ctx.reply(from, msg.left.saturating_add(msg.right));
        }
    }
    Ok(())
});
# let _ = spec;
```

Use `cast` (`cast_blocking`) for fire-and-forget updates and `send`
(`send_blocking`) for bare info messages:

```rust
# use dreamvm::prelude::*;
#[derive(Clone, Decode, Encode)]
#[term(tuple)]
struct SetLimit(u64);

fn notify(worker: &ProcessHandle) -> Result<(), Box<dyn std::error::Error>> {
    worker.cast_blocking(SetLimit(100))?;
    worker.send_blocking("ping")?;
    Ok(())
}
```

## Handling `Delivery<T>` and `Delivery::Foreign`

`ctx.recv::<T>()` inspects the next mailbox item and classifies it into
`Delivery<T>`: `Call`, `Cast`, `Info`, `Down` (from a process monitor), `Exit`
(from a linked process when `trap_exit(true)` is enabled), `Signal`, cluster
membership notices, or `Foreign(OwnedTerm)`:

```rust
# use dreamvm::prelude::*;
let spec = ProcessSpec::async_task(move |mut ctx| async move {
    ctx.ready();
    while let Some(delivery) = ctx.recv::<String>().await {
        match delivery {
            Delivery::Info(text) => println!("received text: {text}"),
            Delivery::Foreign(term) => eprintln!("ignored unexpected term: {term:?}"),
            _ => {}
        }
    }
    Ok(())
});
# let _ = spec;
```

Because any BEAM process can send any term to a PID, `Delivery::Foreign` keeps
unmatched terms intact as an `OwnedTerm` so your actor can log, forward, or
re-decode them without crashing.

## Addressing actors by registered name

Registering an actor under an `Atom` name lets callers address it through `Node`
without holding a specific `ProcessHandle`:

```rust
# use dreamvm::prelude::*;
# use std::time::Duration;
# #[derive(Clone, Decode, Encode, Request)]
# #[term(tuple)]
# #[reply(i64)]
# struct Add { left: i64, right: i64 }
fn call_named_service(node: &Node) -> Result<i64, Box<dyn std::error::Error>> {
    let sum = node.call_blocking(
        atom("math_service"),
        Add { left: 10, right: 5 },
        Duration::from_secs(1),
    )?;
    Ok(sum)
}
```

Because `Node` resolves `"math_service"` on each call, callers automatically
reach the new replacement PID after a supervisor restarts a crashed worker.

## Common mailbox patterns

### Stash info messages across a startup handshake

`AsyncCtx::recv` and `ThreadCtx::recv` pop from the head of the mailbox. When an
info-only worker waits for a brief initialization notice (`Handshake::Ready`)
before processing plain `Command` info messages, decode and buffer early
`Command` arrivals in a `VecDeque<Command>` with a hard capacity cap
(`MAX_STASH`), replay them once `Ready` arrives, and continue into the
steady-state receive loop:

```rust,no_run
use std::collections::VecDeque;
use dreamvm::prelude::*;

#[derive(Decode)]
enum Handshake {
    Ready,
}

#[derive(Decode)]
enum Command {
    Work(u64),
    Stop,
}

fn run_command(_: u64) {}

const MAX_STASH: usize = 64;

fn build_staged_worker() -> dreamvm::process::AsyncProcessSpec {
    ProcessSpec::async_task(|mut ctx| async move {
        let mut pending = VecDeque::<Command>::new();

        // Phase 1: wait for Ready while buffering early Command info messages.
        loop {
            let Some(delivery) = ctx.recv::<Handshake>().await else {
                return Ok(());
            };
            match delivery {
                Delivery::Info(Handshake::Ready) => break,
                Delivery::Foreign(term) => {
                    if let Ok(cmd) = term.decode::<Command>() {
                        if pending.len() >= MAX_STASH {
                            return Err(ProcessExit::stop(atom("stash_overflow")));
                        }
                        pending.push_back(cmd);
                    }
                }
                _ => {}
            }
        }

        // Replay buffered commands in arrival order before reading new ones.
        while let Some(cmd) = pending.pop_front() {
            match cmd {
                Command::Work(job) => run_command(job),
                Command::Stop => return Ok(()),
            }
        }

        // Phase 2: steady-state command loop.
        while let Some(delivery) = ctx.recv::<Command>().await {
            match delivery {
                Delivery::Info(Command::Work(job)) => run_command(job),
                Delivery::Info(Command::Stop) => break,
                _ => {}
            }
        }
        Ok(())
    })
}
```

This pattern is strictly for one-way `send` streams (such as pubsub events or
peer frames). Do not use a `Foreign` stash on actors that accept synchronous
`call` requests: `ctx.recv::<Handshake>()` only classifies `Delivery::Call` when
the request itself decodes as `Handshake`, so any other `$gen_call` arrives
wrapped inside `Delivery::Foreign` and would be dropped. Actors that serve
`call` requests should finish setup before readiness
(`ServiceSpec::typed_async` / `ServiceSpec::builder_async(init).init_timeout(timeout).build()`), or
decode both phases through one unified protocol enum so early calls receive an
immediate `Err(NotReady)` reply.

### Drain already-queued messages on shutdown

`try_recv` pops a queued message without waiting. Because `Err(TryRecvError::Empty)`
is only a point-in-time snapshot, establish a **producer cutoff** first: stop or
redirect upstream senders *before* sending `Command::Stop` so active producers
cannot starve the drain loop or enqueue new work after `Empty` is observed:

```rust
# use dreamvm::prelude::*;
# use dreamvm::process::TryRecvError;
# #[derive(Decode)]
# enum Command { Work(u64), Stop }
# fn finish_work(_: u64) {}
let worker = ProcessSpec::async_task(|mut ctx| async move {
    while let Some(delivery) = ctx.recv::<Command>().await {
        match delivery {
            Delivery::Info(Command::Work(job)) => finish_work(job),
            // Upstream producers have stopped; flush remaining queued items and exit.
            Delivery::Info(Command::Stop) => loop {
                match ctx.try_recv::<Command>() {
                    Ok(Delivery::Info(Command::Work(job))) => finish_work(job),
                    Ok(_) => {}
                    Err(TryRecvError::Empty) | Err(TryRecvError::Closed) => return Ok(()),
                }
            },
            _ => {}
        }
    }
    Ok(())
});
# let _ = worker;
```

`ThreadCtx::try_recv` uses the same `TryRecvError` return shape, while
`Fiber::try_recv` returns `Option<Delivery<T>>`. Avoid polling `try_recv` in a
spin loop; use `recv` or `recv_timeout` whenever waiting for new messages.

### Reply asynchronously with `TypedCallReply::NoReply`

`TypedGenServer` callbacks run briefly without blocking the scheduler. When a
call triggers background I/O, take the caller's `ReplyTo` handle from
`ServiceContext`, return `TypedCallReply::NoReply` so the actor continues
serving its mailbox, and send the answer later through `Node::reply`:

```rust
# use dreamvm::prelude::*;
# #[derive(Decode, Encode, Request)]
# #[term(tuple)]
# #[reply(u64)]
# struct Lookup { key: u64 }
# async fn fetch_remote(req: Lookup) -> u64 { req.key }
# struct Directory;
# impl TypedGenServer for Directory {
#     type Calls = Lookup;
#     type Cast = NoMessage;
#     type Info = NoMessage;
# }
impl HandleCall<Lookup> for Directory {
    fn handle_call(
        &mut self,
        request: Lookup,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<u64, Self> {
        if let Some(from) = context.take_reply_to() {
            let node = context.node().clone();
            tokio::spawn(async move {
                let value = fetch_remote(request).await;
                let _ = node.reply(from, value);
            });
        }
        TypedCallReply::NoReply
    }
}
```

When a service should instead `.await` inside the call handler while holding
`&mut self` and serializing subsequent mailbox messages until completion,
declare `type Calls = async_calls![Lookup];` and implement
`AsyncHandleCall<Lookup>` (use `ServiceSpec::typed_async` separately when the
service's `init` constructor itself is `async`). If a caller's deadline expires
before `node.reply` runs, DREAM drops the late reply cleanly.

Derived map requests match only their declared keys, so a lookup with an
`id` and an update with `id` and `value` can appear in either order in
`calls!` or `async_calls!`. If a request explicitly uses
`#[term(open_map)]` to accept extra keys, put more specific handlers first.
Tuple and enum tags declared in a call list must be unique.

## What to read next

- [Messaging contract](../reference/rust-sdk/messaging.md): full `Delivery<T>`
  variant table, `{global, Name}` / `{via, Module, Name}` destinations, and
  timers.
- [Messages and terms](messages-and-terms.md): `Encode` and `Decode` wire rules.
- [Errors and process lifecycle](errors-and-lifecycle.md): `Delivery::Down` and
  `Delivery::Exit` handling.
- [Process homes](process-homes.md): choosing `Async`, `Thread`, or `Fiber`
  execution contexts.
