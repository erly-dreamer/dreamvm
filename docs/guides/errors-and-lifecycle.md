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

DREAM catches the unwind and turns it into a `{rust_panic, Message}` exit
signal. That process stops; the VM keeps running; anything linked to or
monitoring the process observes the exit and can act on it. A supervisor sees
an abnormal exit and restarts a fresh process from its factory closure.

This is why "let it crash" is a workable strategy here and not in a typical
Rust service: the blast radius of a panic is one process, and recovery is
already specified somewhere else.

## Normal and abnormal exits

A native process body returns `Result<(), ExitReason>`, and the return value
decides how the process terminates.

- `Ok(())` exits with reason `normal`.
- `Err(reason)` exits with that reason.

`ExitReason` has two constructors, both from the `ExitReasonExt` trait in the
prelude, plus a `Kill` variant:

- `ExitReason::stop(term)` — an arbitrary abnormal reason. This is the general
  let-it-crash exit.
- `ExitReason::shutdown(term)` — a `{shutdown, Reason}` exit, which supervisors
  read as a deliberate stop rather than a failure.
- `ExitReason::Kill` — the untrappable `kill` signal.

```rust
use dreamvm_native::prelude::*;

let worker = ProcessSpec::thread(|mut ctx| {
    ctx.ready();

    if connection_lost {
        return Err(SelectedNativeExitSource::stop(atom("connection_lost")));
    }

    Ok(())
});
```

Async, thread, and fiber bodies return
`Result<(), SelectedNativeExitSource>`. It supplies the same `normal`,
`kill`, `stop`, and `shutdown` intent without constructing a DREAM term outside
the resident scheduler. Typed `stop` and `shutdown` payloads must implement
`Encode + Send + 'static`.

The distinction matters to supervisors. `normal` and `shutdown` are graceful:
the process finished its work or was stopped on purpose. Every other reason is
abnormal, and abnormal is what a `Transient` restart policy reacts to.

`ctx.ready()` marks the end of initialization. Until it is called, the spawn is
still in progress, which is what lets a supervisor's `init_timeout` catch a
process that hangs before it is usable.

## Links: dying together

A link is a symmetric, bidirectional relationship. If either process exits
abnormally, the other receives the same exit signal and dies too, unless it
traps exits.

```rust
ctx.link(worker_pid)?;
```

Use a link when two processes have no independent meaning — a connection and
its reader, say. It prevents the common leak where a worker outlives the thing
it was working for.

A `normal` exit does not propagate through a link. Only abnormal exits do.

## Monitors: watching without dying

A monitor is one-directional and never kills the watcher. Use it when you want
to know that something died but have your own opinion about what to do next.

```rust
let monitor = ctx.monitor(worker_pid)?;
```

When the monitored process exits, a `Delivery::Down` arrives in your mailbox
carrying the monitor ref, the monitored object, and the full exit reason.
`monitor.reference()` is the ref to match it against, which matters when you
are watching several processes at once.

## Trapping exits

A process that traps exits does not die when a linked process exits abnormally.
The signal is converted into a message instead:

```rust
let worker = ProcessSpec::thread(|mut ctx| {
    // Linked exits now arrive as Delivery::Exit messages.
    Ok(())
})
.trap_exit(true);
```

Trapped exits arrive as `Delivery::Exit { pid, reason }`, so the process can
release resources, log, or decide to keep going. This is exactly how
supervisors are built.

`ExitReason::Kill` is the exception: a direct `exit(Pid, kill)` bypasses
`trap_exit` and the target dies with reason `killed`, matching OTP.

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
match vm.stop_blocking() {
    ShutdownOutcome::Drained => println!("application shutdown and hosted retirement completed"),
    ShutdownOutcome::TimedOut => eprintln!("deadline elapsed; retirement may remain pending"),
    other => eprintln!("shutdown ended early: {other:?}"),
}
```

`Drained` is the only outcome that means a clean stop. `TimedOut` means the
cooperative deadline elapsed; a blocked Rust destructor may still be running.
`SchedulerStopped` and
`SchedulerPanicked` mean the scheduler was already gone. Treat anything other
than `Drained` as a signal worth reporting — ignoring the return value is how a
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
