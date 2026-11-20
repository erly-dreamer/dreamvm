# Errors and process lifecycle

Failure handling is where the BEAM process model earns its reputation, and it
is the part that surprises Rust developers most. This guide covers what happens
when a native Rust process panics, how a process chooses its exit reason, how
links and monitors let processes react to each other's death, and how to shut
the VM down without losing work.

## Rust panics are contained

In an ordinary Rust program a panic in a thread or a Tokio task either aborts
the process or has to be caught by hand with `catch_unwind`. In DREAM, a panic
inside a native process is contained the same way a crash in an Erlang process
is.

DREAM catches the unwind and turns it into an exit with reason
`{rust_panic, Message}`, whether the panic happened in a typed service, an
async, thread, or fiber process. That process stops; the VM keeps running; anything linked to or monitoring the process
observes the exit and can act on it. A supervisor sees
an abnormal exit and restarts a fresh process from its factory closure.

This is why "let it crash" is a workable strategy here and not in a typical
Rust service: the blast radius of a panic is one process, and recovery is
already specified somewhere else.

## Normal and abnormal exits

A native process body returns `Result<(), FiberExit>`, and the return value
decides how the process terminates:

- `Ok(())` exits with reason `normal`.
- `Err(FiberExit::stop(reason))` exits with that abnormal reason. This is the
  general let-it-crash exit.
- `Err(FiberExit::shutdown(""))` exits with `shutdown`, which supervisors read
  as a deliberate stop rather than a failure.

```rust
use dreamvm_native::prelude::*;

# let connection_lost = false;
let worker = ProcessSpec::thread(move |mut ctx| {
    ctx.ready();

    if connection_lost {
        return Err(FiberExit::stop(atom("connection_lost")));
    }

    Ok(())
});
# let _ = worker;
```

A body's exit reason is an atom. When a stop needs an arbitrary term as its
reason, use a typed service's stop action, which takes an `OwnedTerm`.

The distinction matters to supervisors. `normal` and `shutdown` are graceful:
the process finished its work or was stopped on purpose. Every other reason is
abnormal, and abnormal is what a `Transient` restart policy reacts to.

`ctx.ready()` marks the end of initialization; so do the first receive and the
body returning. Until then the spawn call is still waiting, which is what lets
`ProcessSpec::init_timeout` catch a process that hangs before it is usable. An
error or panic before that point makes the spawn return
`SpawnError::InitFailed` instead of starting a process that is already dead.

## Links: dying together

A link is a symmetric, bidirectional relationship. If either process exits
abnormally, the other receives the same exit signal and dies too, unless it
traps exits.

```rust
# use dreamvm_native::prelude::*;
# use dreamvm_native::process::AsyncCtx;
# fn example(ctx: &AsyncCtx, worker_pid: &Pid) -> Result<(), Box<dyn std::error::Error>> {
ctx.link(worker_pid)?;
# Ok(())
# }
```

Use a link when two processes have no independent meaning — a connection and
its reader, say. It prevents the common leak where a worker outlives the thing
it was working for.

A `normal` exit does not propagate through a link. Only abnormal exits do.

## Monitors: watching without dying

A monitor is one-directional and never kills the watcher. Use it when you want
to know that something died but have your own opinion about what to do next.

```rust
# use dreamvm_native::prelude::*;
# use dreamvm_native::process::AsyncCtx;
# fn example(ctx: &AsyncCtx, worker_pid: &Pid) -> Result<(), Box<dyn std::error::Error>> {
let monitor = ctx.monitor(worker_pid)?;
# let _ = monitor;
# Ok(())
# }
```

When the monitored process exits, a `Delivery::Down` arrives in your mailbox
carrying the monitor ref, the monitored object, and the full exit reason.
`monitor.reference()` is the ref to match it against, which matters when you
are watching several processes at once.

## Trapping exits

A process that traps exits does not die when a linked process exits abnormally.
The signal is converted into a message instead:

```rust
# use dreamvm_native::prelude::*;
let worker = ProcessSpec::async_task(|mut ctx| async move {
    // Linked exits now arrive as Delivery::Exit messages.
    while let Some(delivery) = ctx.recv::<String>().await {
        if let Delivery::Exit { pid, reason, .. } = delivery {
            eprintln!("linked process {pid} exited: {reason:?}");
        }
    }
    Ok(())
})
.trap_exit(true);
# let _ = worker;
```

Trapped exits arrive as `Delivery::Exit { pid, reason_atom, reason }`, so the
process can release resources, log, or decide to keep going. This is exactly
how supervisors are built.

`kill` is the exception: `exit(Pid, kill)` bypasses `trap_exit` and the target
dies with reason `killed`, matching OTP.

## Prefer supervision to hand-rolled links

Links and monitors are the primitives, but most code should not use them
directly. A supervisor already encodes "watch this child, and restart it under
these conditions" as data, which is easier to read and change than the
equivalent hand-written logic.

See [Supervision](supervision.md) for `SupervisorSpec`, restart types, and
child specifications.

## Graceful shutdown

`vm.stop_blocking()` (or `vm.stop().await`) drains the VM: supervisors stop
their children according to each child's `Shutdown` policy. Remaining hosted
services are cancelled without orderly terminate callbacks, and the VM waits
for their original state and captures to retire.

It takes no arguments and returns a `ShutdownOutcome` describing what actually
happened:

```rust
# use dreamvm_native::prelude::*;
# fn example(vm: Vm) {
match vm.stop_blocking() {
    ShutdownOutcome::Drained => println!("application shutdown and hosted retirement completed"),
    ShutdownOutcome::TimedOut => eprintln!("deadline elapsed; retirement may remain pending"),
    ShutdownOutcome::Halted { status } => eprintln!("BEAM code halted the VM with status {status}"),
}
# }
```

`Drained` is the only outcome that means a clean stop. `TimedOut` means the
cooperative deadline elapsed; a blocked Rust destructor may still be running.
`Halted` means BEAM code called `init:stop/1` or `halt/1`, which stops every
process at once, as OTP's halt does.
Treat anything other than `Drained` as a signal worth reporting — ignoring the return value is how a
partial shutdown becomes invisible.

## `Result` or let-it-crash?

Both, for different things.

Use `Result` for outcomes that are part of the protocol: an invalid password, a
malformed request body, a lookup that found nothing. These are expected, the
caller has something sensible to do about them, and they should not disturb the
process.

Let the process crash for broken invariants: a state machine reaching an
impossible state, a required configuration key missing, a dependency that has
failed in a way retrying at this level cannot fix. Threading such an error
upward through layers that cannot handle it adds code without adding recovery.
Crashing hands the problem to the supervisor, which restarts the process with
clean state — often the only reliable repair available.

The dividing question is not "how bad is this?" but "does the caller have a
better response than starting over?"

## What to read next

- [The process model](../concepts/process-model.md) — why isolation makes
  let-it-crash a repair rather than a gamble.
- [Supervision](supervision.md) — restart policies and child specs.
- [Messaging](messaging.md) — how `Delivery::Down` and `Delivery::Exit` reach a
  receive loop.
