# Ownership and lifetime

Erlang has one VM per OS process, started by the runtime before your code runs.
DREAM does not: a Rust application creates a VM as a value, holds it, and stops
or drops it. That single difference explains most of the SDK's shape.

## One owner, many routes

Three types reach a running VM, and only one of them owns it.

- **`Vm`** owns the VM. Its lifetime is the VM's lifetime.
- **`Node`** is a handle for spawning processes, sending messages, and making
  calls. Cheap to clone, and clones are equal peers.
- **`ProcessHandle`** routes to one process.

```rust,ignore
let vm = Vm::start_blocking(VmConfig::new())?; // Unique owner of threads and shutdown
let node = vm.node();                          // Cheap, cloneable client handle
let worker = node.spawn_service_blocking(ServiceSpec::typed(|| {
    RateLimiter::new(5, Duration::from_secs(10))
}))?;

drop(node);    // Leaves the VM and worker running
drop(worker);  // Leaves the worker running inside the VM

// Graceful drain stops supervisors and waits up to each child's shutdown budget:
assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
```

`Node` and `ProcessHandle` are routes, not shares. Dropping either leaves the
process and the VM running; cloning a `Node` a hundred times keeps nothing
alive. Only the `Vm` value decides when the VM stops.

This is the ordinary Rust distinction between an owner and a handle, applied to
a runtime. A pid does not keep an Erlang process alive either, and in DREAM the
`Vm` value gives your host application explicit control over when the entire
runtime drains.

## Stopping and dropping differ

`Vm::stop` performs a graceful, bounded drain: supervisors stop their children,
processes get their configured shutdown budget, and the call reports a
`ShutdownOutcome`. Dropping the `Vm` instead tears the VM down immediately.

Both are legitimate. `stop` is what a service does on `SIGTERM`; drop is what a
test does when it no longer cares. Because they carry different guarantees, a
program that needs work to finish calls `stop` and inspects its outcome rather
than letting `Vm` fall out of scope.

## Handles remember their VM

Several VMs can run in one OS process with independent state. That makes pid
collisions across VMs possible, so a `ProcessHandle` carries which VM created
it and refuses to route anywhere else. `pid()` preserves that provenance;
`beam_pid()` is the explicit projection to a canonical pid, for protocol and
diagnostic boundaries that need one.

Independent VM state is not isolation. VMs in one process share an allocator,
native code, and process-wide host facilities, so a segfault or an exhausted
address space takes all of them. See
[trust and isolation boundaries](trust-and-isolation.md) for what that means in
practice.

## The Tokio runtime is owned or borrowed

By default a VM creates and owns a Tokio runtime. An application that already
runs Tokio can lend its own with `VmConfig::tokio_handle`.

Borrowed means borrowed: the runtime must outlive the VM, and DREAM never shuts
it down. Stopping the VM leaves your runtime running when DREAM is a component
inside a larger Rust program rather than the program itself.

The SDK does not re-export Tokio. A host that lends a runtime declares its own
Tokio dependency, so the version is the host's choice rather than something the
SDK pins on its behalf.

## Cancellation commits at a defined point

Rust futures can be dropped at any await point, so every async operation needs
an answer to "what happened if I stop waiting?" DREAM's answer is that an
operation cleans up whatever it owns, and nothing else.

Three patterns cover most of it:

- **Request waits own reply tracking.** Cancelling a host-side `Node::call` or
  an admitted process-owned request unregisters its reply alias and monitor
  without stopping the target server or caller. Dispatched process-owned apply
  and generated process imports retain their process-terminal cancellation
  policy. `Node::with_process` also owns its caller's lifetime.
- **Some operations commit on first poll, others on success.** `link`,
  `monitor`, and timer creation publish nothing until the poll that returns
  success, so an abandoned future leaves no link and no live timer. Removals
  such as `unlink` and `demonitor` commit their scheduler work on first poll,
  so dropping them abandons the result rather than the effect.
- **Delivery is irrevocable once accepted.** Dropping a send before the VM
  accepts it sends nothing. After it returns `Ok(())`, the message is queued
  and cannot be recalled.

Process bodies are cancelled cooperatively. Async and thread homes see their
mailbox `recv` return `None` and must return promptly; a fiber is dropped on
its scheduler thread and unwinds normally. DREAM cannot interrupt an arbitrary
blocking call, so a thread body stuck inside FFI runs until that call returns.

The exact commit boundary for each operation family is listed per operation in
[Lifecycle and cancellation](../reference/rust-sdk/lifecycle.md).

## Practical defaults

- Hold the `Vm` where the application's lifetime is decided, usually `main` or
  a top-level struct, and pass `Node` clones everywhere else.
- Call `stop` and check for `Drained` when work must finish.
- Prefer the async operations inside async code. The `_blocking` variants park
  a real thread, and calling one from a scheduler slot, a fiber, or a
  current-thread runtime panics rather than deadlocking quietly.

## Related

- [Embedding DREAM](../guides/embedding.md) walks through a host that owns
  `main()` and lends its runtime.
- [Errors and process lifecycle](../guides/errors-and-lifecycle.md) covers exit
  reasons and shutdown outcomes.
- [The process model](process-model.md) explains what the processes being owned
  actually are.
