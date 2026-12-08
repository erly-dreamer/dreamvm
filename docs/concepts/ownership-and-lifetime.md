# Ownership and lifetime

When you start an Erlang application, the VM is already running. In an
embedded Rust application, your code starts the VM and holds it as a value.
That gives the host a place to decide when every process in that VM should
shut down together.

## One owner, many routes

`Vm` owns the running VM. Its `Node` handle lets you spawn processes, send
messages, and make calls. A `ProcessHandle` addresses one process, much as an
Erlang pid (process identifier) does.

```rust
use dreamvm::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start_blocking(VmConfig::new())?;
    let client = vm.node().clone();
    drop(client);
    let outcome = vm.stop_blocking();
    match outcome {
        ShutdownOutcome::Drained => Ok(()),
        _ => Err("VM did not drain".into()),
    }
}
```

Dropping the client gives up one route into the VM. The owner can still use
`vm.node()` or, as here, stop the VM and inspect the outcome. Likewise, a
worker keeps running if you drop the handle you used to address it.

## Stopping and dropping differ

When a service receives its shutdown signal, `Vm::stop` gives supervisors,
applications, and processes a shared budget to finish. `ShutdownOutcome::Drained`
means the drain completed. At the deadline the VM terminates the remaining
processes and reports `TimedOut`. Cleanup and thread joins can still take time
if a Rust worker is inside a blocking call.

Dropping the owning `Vm` skips the cooperative drain. Call `stop` explicitly
when your application needs to observe shutdown.

## Handles remember their VM

Two VMs embedded in the same Rust program can allocate the same local pid
number. A `ProcessHandle` remembers its VM, so passing it to the other VM
can't accidentally address a different worker. Its `pid()` keeps that
provenance. Use `beam_pid()` when a protocol or diagnostic needs the BEAM
identifier by itself.

The VMs have separate registries and lifetimes, but they share an OS address
space. The [trust and isolation boundaries](trust-and-isolation.md) explain
what happens when native code fails in that shared space.

## The Tokio runtime is owned or borrowed

Tokio provides timers and asynchronous I/O for Rust code. By default DREAM
creates its own Tokio runtime. If the host already uses Tokio, it can lend a
runtime handle through `VmConfig::tokio_handle` and keep that runtime alive
until the VM stops. The host can then continue using its timers and I/O.

Declare Tokio as a dependency in the host when you use it directly.

## Cancellation commits at a defined point

In Rust, dropping a future means the caller has stopped waiting. What happens
inside the VM depends on what that caller owned.

- A request timeout retires the caller's reply alias and monitor. If the
  server already received the request, it can still finish the work. Once
  the VM accepts a send, the sender can't recall the message.
- Inside an async Rust process, `ctx.link` and `ctx.monitor` queue their
  signals before returning. A later `.await` doesn't undo them. Use
  `ctx.unlink` or `ctx.demonitor` to remove them explicitly.
- With `Node::with_process`, the future owns a temporary process as well as
  its mailbox. Dropping it early terminates that process. Cancelling an
  already dispatched process-owned BEAM `apply` also ends its caller.

When a process exits, async and thread receive loops see `recv` return
`None`. A fiber unwinds on its scheduler thread. A thread blocked in a
foreign library can return only when that library lets it, so give the worker
a way to finish. The [lifecycle reference](../reference/rust-sdk/lifecycle.md)
covers the outcome for each kind of operation.

## Practical defaults

Keep the `Vm` in `main` or the service that controls application shutdown,
and pass `Node` clones to components that need to contact workers. Use async
methods from async code. The `_blocking` methods park an OS thread and panic
if called from a DREAM scheduler, a fiber, or a current-thread Tokio runtime.

## Related

- [Embedding DREAM](../guides/start/02-start-from-rust.md) walks through a host that owns its VM.
- [Errors and process lifecycle](../guides/actors/03-supervision-and-failure.md) explains exit reasons and shutdown outcomes.
- [The process model](process-model.md) shows how a supervisor takes responsibility for a worker.
