# Rust process recipes

These small patterns cover mailbox work that appears in many native services.
They assume `use dreamvm_native::prelude::*;` and a running `Vm`. Recipes that
need supervision or receive errors import those names from `process`. Start
with [Coming from Rust](../guides/coming-from-rust.md) if the process homes or
typed message codec are new to you.

## Keep a message for the next protocol phase

Async and thread receives take the head of the mailbox. If a service has a
short, explicit phase change, it can keep messages that belong to the next
phase and decode them later:

```rust
# use std::collections::VecDeque;
# use dreamvm_native::prelude::*;
# #[derive(Decode)]
# enum Handshake { Ready }
# #[derive(Decode)]
# enum Command { Work(u64) }
# fn handle_running_message(_: Command) {}
let worker = ProcessSpec::async_task(|mut ctx| async move {
    let mut later = VecDeque::<OwnedTerm>::new();

    while let Some(delivery) = ctx.recv::<Handshake>().await {
        match delivery {
            Delivery::Info(Handshake::Ready) => break,
            Delivery::Foreign(term) => later.push_back(term),
            _ => {}
        }
    }

    while let Some(term) = later.pop_front() {
        if let Ok(command) = term.decode::<Command>() {
            handle_running_message(command);
        }
    }
    Ok(())
});
# let _ = worker;
```

`Delivery` owns its data, and `Foreign` keeps the original term intact, so the
queue does not borrow from the process mailbox. Keep this pattern for bounded
phase transitions. An ever-growing stash is an unbounded mailbox under another
name.

Do not silently stash a decoded `Call`. It owns the caller's `ReplyTo`, and the
caller may time out while the request waits. Reply with a useful protocol
result, process the call now, or make delayed service explicit.

## Drain messages that are already queued

`try_recv` takes the next message without waiting. It is useful after an
explicit stop command when the service promises to finish work that has
already reached its mailbox:

```rust
# use dreamvm_native::prelude::*;
# use dreamvm_native::process::TryRecvError;
# #[derive(Decode)]
# enum Command { Work(u64) }
# fn finish_queued(_: Delivery<Command>) {}
let worker = ProcessSpec::async_task(|mut ctx| async move {
    // ... after the stop command arrives:
    loop {
        match ctx.try_recv::<Command>() {
            Ok(delivery) => finish_queued(delivery),
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Closed) => return Ok(()),
        }
    }
    Ok(())
});
# let _ = worker;
```

An empty result is only a snapshot. A sender can enqueue another message after
the drain finishes. Define the cutoff in the protocol, for example by stopping
new producers before sending the stop command. Do not poll `try_recv` in a busy
loop while waiting for future work; return to `recv` instead. `ThreadCtx` has
the same `try_recv`.

A fiber's `try_recv` returns `None` when nothing is queued:

```rust
# use dreamvm_native::prelude::*;
# #[derive(Decode)]
# enum Command { Work(u64) }
# fn finish_queued(_: Delivery<Command>) {}
let worker = ProcessSpec::fiber(|fiber| {
    while let Some(delivery) = fiber.try_recv::<Command>() {
        finish_queued(delivery);
    }
    Ok(())
});
# let _ = worker;
```

## Reply after work leaves the process

Reply through the process context when the answer is ready in the same body:

```rust
# use dreamvm_native::prelude::*;
# #[derive(Decode, Encode, Request)]
# #[term(tuple)]
# #[reply(u64)]
# struct Lookup { key: u64 }
let worker = ProcessSpec::async_task(|mut ctx| async move {
    while let Some(delivery) = ctx.recv::<Lookup>().await {
        if let Delivery::Call { msg, from } = delivery {
            let _ = ctx.reply(from, msg.key * 2);
        }
    }
    Ok(())
});
# let _ = worker;
```

A typed service that must finish the work elsewhere returns
`TypedCallReply::NoReply`, takes the single-use `ReplyTo` from its context, and
answers later through a `Node`:

```rust
# use dreamvm_native::prelude::*;
# #[derive(Decode, Encode, Request)]
# #[term(tuple)]
# #[reply(u64)]
# struct Lookup { key: u64 }
# async fn fetch(request: Lookup) -> u64 { request.key }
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
                let answer = fetch(request).await;
                let _ = node.reply(from, answer);
            });
        }
        TypedCallReply::NoReply
    }
}
```

A caller that has timed out has already retired its reply alias, so a late
reply is dropped instead of becoming mailbox garbage. The detached task is
outside the service's failure boundary: if it panics or is cancelled, no reply
is sent, and the caller sees `CallError::Timeout`.

## Supervise a typed service

A supervisor needs a recipe it can run again, not a service value it can only
move once. Return fresh state from the child factory:

```rust
# use dreamvm_native::prelude::*;
# struct Counter { value: u64 }
# impl TypedGenServer for Counter {
#     type Calls = NoMessage;
#     type Cast = NoMessage;
#     type Info = NoMessage;
# }
use dreamvm_native::process::{Child, SupervisorSpec};
use std::time::Duration;

# async fn start(node: &Node) -> Result<(), Box<dyn std::error::Error>> {
let counter = Child::service(
    // The supervisor's id and the process's registered name serve different
    // jobs, so they do not have to match.
    atom("primary_counter"),
    ServiceSpec::typed(|| Counter { value: 0 }).registered(atom("counter")),
);

let supervisor = node
    .spawn_supervisor(
        SupervisorSpec::new()
            .named(atom("counter_supervisor"))
            .intensity(3, Duration::from_secs(60))
            .child(counter),
    )
    .await?;
# let _ = supervisor;
# Ok(())
# }
```

Leave `.registered(...)` off the `ServiceSpec` when the child only needs the
handle returned by `SupervisorHandle::children`. If the service implements
`TypedHibernate`, use `ServiceSpec::hibernating_typed` and pass its
`HibernateAfter` policy. The factory runs for the first child and every
restart. Factories run briefly on a VM scheduler thread, so use them to
assemble state from ready values rather than to wait on network or filesystem
work.

For a raw `GenServer` that implements `Hibernate`, use
`ServiceSpec::hibernating_gen_server` inside `Child::service`. It runs `G::init`
for every replacement and keeps the same `HibernateAfter` policy across
restarts.

## Supervise a restartable process home

A supervisor child is a factory, not one `ProcessSpec`. Each restart needs a
fresh process body because the body closure is consumed when it starts:

```rust
# use dreamvm_native::prelude::*;
# #[derive(Decode)]
# enum Command { Work(u64) }
# fn handle(_: Delivery<Command>) -> Result<(), FiberExit> { Ok(()) }
use dreamvm_native::process::{Child, RestartType, Shutdown, SupervisorSpec};
use std::time::Duration;

# async fn start(node: &Node) -> Result<(), Box<dyn std::error::Error>> {
let worker = Child::process(atom("worker"), || {
    ProcessSpec::async_task(|mut ctx| async move {
        while let Some(delivery) = ctx.recv::<Command>().await {
            handle(delivery)?;
        }
        Ok(())
    })
    .registered(atom("worker"))
    .init_timeout(Duration::from_secs(1))
})
.restart(RestartType::Transient)
.shutdown(Shutdown::Timeout(Duration::from_secs(5)));

let supervisor = node
    .spawn_supervisor(
        SupervisorSpec::new()
            .named(atom("worker_supervisor"))
            .intensity(3, Duration::from_secs(60))
            .child(worker),
    )
    .await?;
# let _ = supervisor;
# Ok(())
# }
```

`Transient` restarts after an abnormal exit, but not after `normal`, `shutdown`,
or `{shutdown, Reason}`. Use `Permanent` when every exit should restart and
`Temporary` when no exit should. Keep blocking libraries in a thread child and
use a fiber child for short scheduler-coupled receive loops; the supervision
shape stays the same.

The checked [native supervision example](../../examples/native-supervision/)
shows a complete restart and registered-name handoff. The
[process homes example](../../examples/process-homes/) combines supervision,
links, thread admission, and all three homes in a Rust-only runtime.

## Add and remove supervised children at runtime

`spawn_supervisor` returns a `SupervisorHandle`. It behaves like the
supervisor's process handle and also owns the named-child controls:

```rust
# use dreamvm_native::prelude::*;
# use dreamvm_native::process::{AsyncProcessSpec, Child, SupervisorHandle};
# fn report_worker() -> AsyncProcessSpec {
#     ProcessSpec::async_task(|_ctx| async { Ok(()) })
# }
# async fn manage(supervisor: &SupervisorHandle) -> Result<(), Box<dyn std::error::Error>> {
let worker_id = atom("report_worker");
let worker = supervisor
    .start_child(Child::process(worker_id.clone(), report_worker))
    .await?;

// The snapshot contains a ProcessHandle for every running child.
let children = supervisor.children().await?;

supervisor.terminate_child(worker_id.clone()).await?;
let replacement = supervisor.restart_child(worker_id.clone()).await?;
assert_ne!(worker.pid(), replacement.pid());

supervisor.terminate_child(worker_id.clone()).await?;
supervisor.delete_child(worker_id).await?;
# let _ = children;
# Ok(())
# }
```

Termination waits for the shutdown policy to settle. A non-temporary child
keeps its specification in the stopped state, so it can be restarted or
deleted. A temporary child removes itself when terminated. Delete rejects a
running child, which makes an accidental loss of supervision state visible.

The blocking methods have the same names with a `_blocking` suffix. They run
directly on ordinary threads and in `tokio::task::spawn_blocking`. A direct
multi-thread Tokio call hands its worker off, but prefer the async method so the
rest of the task can continue; a current-thread runtime panics.

## Continue from here

- [Messaging](../reference/rust-sdk/messaging.md) lists every `Delivery` variant and destination
  form.
- [Failures and cancellation](../reference/rust-sdk/lifecycle.md) covers exit reasons, init
  acknowledgement, restart policy, and cleanup.
- [Choosing a process home](../reference/rust-sdk/process-homes.md) compares async tasks, bounded threads,
  fibers, and typed services.
