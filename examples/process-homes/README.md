# Choose where a Rust process runs

**Why this matters.** Not all work fits the same execution model. Async tasks
are great for I/O-heavy work but cannot run code that truly blocks without
stalling the runtime. OS threads handle blocking calls safely but are expensive
to create in large numbers. BEAM-style fibers (scheduled by the VM) let
thousands of lightweight processes cooperate on a small thread pool, assuming
short computation slices. DREAM gives each process a *home* (Async, Thread, or
Fiber) so you pick the right tradeoff per workload while all three share the
same pids, mailboxes, links, and supervision. This example runs one job through
all three homes to show how they interact.

## File Map

| File | Role | What it contains |
| --- | --- | --- |
| [`src/main.rs`](src/main.rs) | **DREAM / Domain Code & Entrypoint** | Shared job protocol across Async, Thread, and Fiber processes, supervisor restart, thread ceiling check, and test |
| [`Cargo.toml`](Cargo.toml) | **Build Scaffolding** | Manifest enabling `dreamvm`'s `actors` and `fiber` features |

This example runs one small job through DREAM's three receive-loop process
homes:

- a thread process owns a blocking operation, replies, and then exits with a
  failure reason; its Rust-authored supervisor creates a fresh instance;
- an async process waits for that operation and sends its result onward;
- a linked fiber waits for the result with straight-line, blocking-looking code
  and observes the worker's exit while the scheduler continues running other
  processes.

All three decode the same typed job protocol. They use DREAM pids, mailboxes,
links, and isolated failures without linking the BEAM execution engine. The
example also sets the thread-process ceiling to one and proves that a second
thread process is rejected immediately. A fiber calls an async process, then
that async process calls the blocking worker through its own `AsyncCtx`. Both
same-pid requests use the native monitor-alias protocol on this native-only
runtime.

The manifest makes the boundary explicit:

```toml
dreamvm = { path = "../../crates/dreamvm", default-features = false, features = ["actors", "fiber"] }
```

Run it from the DREAM repository root:

```console
cargo run --manifest-path examples/process-homes/Cargo.toml
```

Expected output:

```text
job result: 42
runtime: minimal
thread overflow: rejected
worker exit: observed
worker restart: observed
shutdown: Drained
```

The test makes the same assertions:

```console
cargo test --manifest-path examples/process-homes/Cargo.toml
```

The blocking worker is a transient supervisor child:

```rust
let child = Child::process(atom("blocking_worker"), move || {
    ProcessSpec::thread(move |mut ctx| {
        // ... receive one job ...
        Err(ProcessExit::stop("job_worker_retired".to_owned()))
    })
    .registered(atom("blocking_worker"))
})
.restart(RestartType::Transient);

let supervisor = node.spawn_supervisor_blocking(
    SupervisorSpec::new().child(child),
)?;
```

`Child::process` takes a factory because a `ProcessSpec` owns an `FnOnce` body.
The factory returns a fresh spec for the initial start and every restart.
`spawn_supervisor_blocking` returns a VM-scoped `SupervisorHandle`;
applications do not need the scheduler or the Tokio handle that drives the
supervisor.

Tokio remains the engine beneath `ProcessSpec::async_task`; DREAM does not
replace it. DREAM adds the process policy this example would otherwise assemble
from tasks, channels, thread permits, join tracking, and custom failure
messages. Use the async home for asynchronous libraries and I/O. Use the thread
home when an API genuinely blocks, and set a deliberate thread ceiling. Use
the fiber home for short sequential receive loops whose waits should cooperate
with the VM scheduler. For callback-shaped services with state and standard
OTP lifecycle callbacks, start with `TypedGenServer` instead.

See the [process lifecycle guide](../../docs/reference/rust-sdk/lifecycle.md) for
links, exit reasons, init timeouts, and supervision.
