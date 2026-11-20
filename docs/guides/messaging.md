# Messaging

Every interaction between a Rust process and the rest of a DREAM system is a
message. This guide covers the three message shapes, how a typed receive loop
handles them, how to reach a process you only know by name, and what all of it
looks like from the BEAM side.

## Three shapes

DREAM uses the same three shapes OTP does, and they mean the same things:

- **Call** — a synchronous request. The caller waits for a reply and gets a
  typed value back. Wire shape: `{'$gen_call', From, Msg}`.
- **Cast** — fire-and-forget. The caller returns as soon as the message is
  queued. Wire shape: `{'$gen_cast', Msg}`.
- **Info** — a plain message with no envelope at all. Whatever term you sent
  lands in the mailbox as-is.

An Elixir `GenServer.call/2` and a Rust `call_blocking` produce the identical
envelope, which is why a Rust service needs no bridge protocol to be callable
from Elixir.

## Calls

A call needs a request type that declares what it replies with:

```rust
use dreamvm_native::prelude::*;
use std::time::Duration;

#[derive(Clone, Decode, Encode, Request)]
#[term(tuple)]
#[reply(i64)]
struct Add {
    left: i64,
    right: i64,
}

fn example(worker: &ProcessHandle) -> Result<(), Box<dyn std::error::Error>> {
    let answer = worker.call_blocking(
        Add { left: 20, right: 22 },
        Duration::from_secs(2),
    )?;

    assert_eq!(answer, 42);
    Ok(())
}
```

Every call takes a `Duration`. The callee may have crashed or may be
saturated; the timeout bounds how long you wait to find out.

On the receiving side, a call arrives as `Delivery::Call { msg, from }`. The
`from` handle is the capability to answer, and replying consumes it, so the
type system rules out replying twice:

```rust
# use dreamvm_native::prelude::*;
# #[derive(Clone, Decode, Encode, Request)]
# #[term(tuple)]
# #[reply(i64)]
# struct Add { left: i64, right: i64 }
let spec = ProcessSpec::async_task(move |mut ctx| async move {
    ctx.ready();
    while let Some(delivery) = ctx.recv::<Add>().await {
        if let Delivery::Call { msg, from } = delivery {
            let _ = ctx.reply(from, msg.left + msg.right);
        }
    }
    Ok(())
});
# let _ = spec;
```

## Casts

Use a cast when there is nothing useful to wait for, or when the reply will
come back later as its own message.

```rust
# use dreamvm_native::prelude::*;
#[derive(Clone, Decode, Encode)]
#[term(tuple)]
struct SetValue(i64);

fn send_cast(worker: &ProcessHandle) -> Result<(), Box<dyn std::error::Error>> {
    worker.cast_blocking(SetValue(100))?;
    Ok(())
}
```

`cast_blocking` returns once the VM has queued the message. Success means the
message is on its way to the mailbox, not that anything has processed it — the
same guarantee Erlang's `!` gives.

## Info messages

A plain send delivers the bare term, with no OTP envelope wrapped around it.
This is what you want when the sender is arbitrary BEAM code that knows nothing
about `gen_server`, or when you are receiving timer and system messages.

BEAM code can choose a process's mailbox storage with
`process_flag(message_queue_data, on_heap)` or `off_heap`. The choice affects
how queued messages participate in the process heap and garbage collection;
it does not change their order or the terms received.

```rust
# use dreamvm_native::prelude::*;
fn send_info(worker: &ProcessHandle) -> Result<(), Box<dyn std::error::Error>> {
    worker.send_blocking("ping")?;
    Ok(())
}
```

## Receiving as a typed selective receive

`ctx.recv::<T>()` takes the next message and classifies it, returning a
`Delivery<T>`:

```rust
# use dreamvm_native::prelude::*;
let spec = ProcessSpec::async_task(move |mut ctx| async move {
    ctx.ready();
    while let Some(delivery) = ctx.recv::<String>().await {
        match delivery {
            Delivery::Info(text) => println!("got text: {text}"),
            Delivery::Foreign(term) => eprintln!("ignored unexpected term: {term:?}"),
            _ => {}
        }
    }
    Ok(())
});
# let _ = spec;
```

The variants cover calls, casts, info, `Delivery::Down` from a monitor, and
`Delivery::Exit` from a trapped link.

`Delivery::Foreign` is the variant to plan for. The BEAM is dynamically typed
and any process may send any term to any mailbox, so a message matching neither
an OTP envelope nor your protocol is a routine thing to receive. DREAM hands it
back whole, as the original untouched term, and your process decides whether to
log it, forward it, or ignore it.

Rust's static typing holds inside your process; `Foreign` is where the
dynamically typed world outside it arrives.

## Sending to a registered name

You do not always hold a handle. A process registered under an atom name can be
reached through the node, which resolves the name at send time:

```rust
# use dreamvm_native::prelude::*;
# use std::time::Duration;
# #[derive(Clone, Decode, Encode, Request)]
# #[term(tuple)]
# #[reply(i64)]
# struct Add { left: i64, right: i64 }
fn call_by_name(node: &Node) -> Result<i64, Box<dyn std::error::Error>> {
    let answer = node.call_blocking(
        atom("math_service"),
        Add { left: 10, right: 5 },
        Duration::from_secs(1),
    )?;
    Ok(answer)
}
```

Because the lookup happens per call, this keeps working after a supervisor has
restarted the target under a new pid. That is the usual reason to register a
name rather than pass a handle around.

## Async and blocking variants

Every operation shown here has both forms: `call`/`call_blocking`,
`cast`/`cast_blocking`, `send`/`send_blocking`. Use the `async` form inside a
Tokio task or an async process, and the `_blocking` form from a thread process
or ordinary synchronous Rust. A `_blocking` method parks its thread: on a
multi-thread Tokio worker it pauses the rest of that task, and on a
current-thread runtime, a DREAM scheduler thread, or a fiber it panics.

## What to read next

- [Messages and terms](messages-and-terms.md) — how a Rust type becomes a term.
- [Errors and process lifecycle](errors-and-lifecycle.md) — `Delivery::Down`
  and `Delivery::Exit` in context.
- [Process homes](process-homes.md) — which receive API each home offers.
