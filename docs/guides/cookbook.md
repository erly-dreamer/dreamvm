# Rust process recipes

These small patterns cover mailbox work that appears in many native services.
They assume `use dreamvm_native::prelude::*;` and a running `Vm`. Recipes
that need mailbox internals, fiber deadlines, or supervision policy import
those specialist names from `messaging` or `process`. Start with [Coming from
Rust](../guides/coming-from-rust.md) if the process homes or typed message codec are
new to you.

## Keep a message for the next protocol phase

Async and thread receives take the head of the mailbox. If a service has a
short, explicit phase change, it can retain raw messages that belong to the
next phase and classify them later:

```rust,ignore
use std::collections::VecDeque;
use dreamvm_native::messaging::{KernelMask, classify};

let mut later = VecDeque::<OwnedTerm>::new();

while let Some(delivery) = ctx.recv::<Handshake>().await {
    match delivery {
        Delivery::Info(Handshake::Ready) => break,
        Delivery::Foreign(term) => later.push_back(term),
        Delivery::Call { from, .. } => {
            let _ = ctx.reply(from, HandshakeReply::NotReady);
        }
        _ => {}
    }
}

while let Some(term) = later.pop_front() {
    handle_running_message(classify::<Command>(term, KernelMask::EMPTY));
}
```

`Delivery` owns its data, and `Foreign` keeps the original term intact, so the
queue does not borrow from the process mailbox. Keep this pattern for bounded
phase transitions. An ever-growing stash is an unbounded mailbox under another
name.

Do not silently stash a decoded `Call`. It owns the caller's `ReplyTo`, and the
caller may time out while the request waits. Reply with a useful protocol
result, process the call now, or make delayed service explicit.

Fibers can avoid a manual stash when waiting for one of several known reply,
monitor, or timer references:

```rust,ignore
use std::time::Duration;

let delivery = fiber.recv_refs::<Command>(&pending_refs, Duration::from_millis(500))?;
```

Other mailbox entries remain in place. Prefer `Fiber::call` for one request;
it owns the reply reference, monitor, deadline, and cleanup.

## Drain messages that are already queued

`AsyncCtx::probe().await` asks the resident owner to inspect eligible mail.
`ThreadCtx::probe` blocks its admitted thread for the same owner roundtrip.
Neither waits for a later arrival. These are useful after an explicit stop
command when the service promises to finish work
that has already reached its mailbox:

```rust,ignore
use dreamvm_native::process::TryRecvError;

loop {
    match ctx.probe::<Command>().await {
        Ok(delivery) => finish_queued(delivery),
        Err(TryRecvError::Empty) => break,
        Err(TryRecvError::Closed) => return Ok(()),
    }
}
```

An empty result is only a snapshot. A sender can enqueue another message after
the drain finishes. Define the cutoff in the protocol, for example by stopping
new producers before sending the stop command. Do not poll a probe or `try_recv` in a busy
loop while waiting for future work; return to `recv` instead.

Fibers expose the same nonblocking idea without a closed state:

```rust,ignore
while let Some(delivery) = fiber.try_recv::<Command>() {
    finish_queued(delivery);
}
```

## Reply after work leaves the process

Reply through the process context when possible. It preserves the process as
the sender for tracing and sequential-trace propagation:

```rust,ignore
let _ = ctx.reply(from, answer);
```

If work must continue in a detached task, move the single-use `ReplyTo` into
that task and reply through a cloned `Node`:

```rust,ignore
let reply_node = node.clone();

if let Some(Delivery::Call { msg, from }) = ctx.recv::<Lookup>().await {
    let reply_node = reply_node.clone();
    tokio::spawn(async move {
        let answer = fetch(msg).await;
        let _ = reply_node.reply(from, answer).await;
    });
}
```

A caller that has timed out has already cancelled its alias, so the late reply
is dropped instead of becoming mailbox garbage. `Node::reply` also rejects a
capability received by another VM, which matters when several unnamed VMs have
overlapping local pid and reference values. The reply waits for bounded VM
ingress capacity; dropping it before ingress accepts the operation sends
nothing. The detached task is outside the process's failure boundary: if it
panics or is cancelled, no reply is sent. For a `TypedGenServer`, prefer
`TypedCallReply::defer`; DREAM then owns this pattern and keeps the service
responsive while the future runs. A deferred future is service-owned: its
panic exits the service with `{rust_panic, Message}`, and service or VM shutdown
cancels it. Use the manual `Node::reply` form only when detached failure
semantics are deliberate.

## Supervise a typed service

A supervisor needs a recipe it can run again, not a service value it can only
move once. Return fresh state from the child factory:

```rust,ignore
use dreamvm_native::process::{Child, ServiceSpec, SupervisorSpec};
use std::time::Duration;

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
```

Leave `.registered(...)` off the `ServiceSpec` when the child only needs the
VM-scoped handle returned by `SupervisorHandle::children`. If the service
implements `TypedHibernate`, use `ServiceSpec::hibernating_typed` and pass its
`HibernateAfter` policy. The factory runs for the first child and every
restart. Factories run briefly on a VM scheduler thread, so use them to
assemble state from ready values rather than to wait on network or filesystem
work.

For a raw `GenServer` that implements `Hibernate`, use
`ServiceSpec::hibernating_gen_server` inside `Child::service`. It runs `G::init`
for every replacement and preserves the same `HibernateAfter` policy across
restarts.

## Supervise a restartable process home

A supervisor child is a factory, not one `ProcessSpec`. Each restart needs a
fresh process body because the body closure is consumed when it starts:

```rust,ignore
use dreamvm_native::process::{Child, RestartType, Shutdown, SupervisorSpec};
use std::time::Duration;

let worker = Child::process(atom("worker"), || {
    ProcessSpec::async_task(|mut ctx| async move {
        while let Some(delivery) = ctx.recv::<Command>().await {
            handle(delivery, &ctx)?;
        }
        Ok(())
    }).registered(atom("worker"))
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

```rust,ignore
let worker_id = atom("report_worker");
let worker = supervisor
    .start_child(Child::process(worker_id.clone(), || report_worker()))
    .await?;

// The snapshot contains a VM-scoped ProcessHandle for every running child.
let children = supervisor.children().await?;

supervisor.terminate_child(worker_id.clone()).await?;
let replacement = supervisor.restart_child(worker_id.clone()).await?;
assert_ne!(worker.pid(), replacement.pid());

supervisor.terminate_child(worker_id.clone()).await?;
supervisor.delete_child(worker_id).await?;
```

Termination waits for the shutdown policy to settle. A non-temporary child
keeps its specification in the stopped state, so it can be restarted or
deleted. A temporary child removes itself when terminated. Delete rejects a
running child; this makes an accidental loss of supervision state visible.

The blocking methods have the same names with a `_blocking` suffix. They run
directly on ordinary threads and in `tokio::task::spawn_blocking`. A direct
multi-thread Tokio call hands its worker off, but prefer the async method so the
rest of the task can continue; a current-thread runtime panics. Once the
supervisor has accepted a state-changing async command, dropping that future
does not undo the operation. Read `children()` when cancelled application work
needs to reconcile its view.

## Continue from here

- [Messaging](../reference/rust-sdk/messaging.md) lists every `Delivery` variant and destination
  form.
- [Failures and cancellation](../reference/rust-sdk/lifecycle.md) covers exit reasons, init
  acknowledgement, restart policy, and cleanup.
- [Choosing a process home](../reference/rust-sdk/process-homes.md) compares async tasks, bounded threads,
  fibers, and typed services.
