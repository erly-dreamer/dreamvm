# Embedding DREAM in a Rust program

`Dream` runs a headless DREAM VM inside a Rust process and gives the host a
cloneable `Node` handle. Use it when a Rust application needs native DREAM
processes or wants to load and call BEAM modules without starting the `dreamvm`
command-line program.

## Start a headless VM

```rust,no_run
use dreamvm_native::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dream = Dream::start(DreamConfig::headless())?;
    let node = dream.node().clone();

    // Spawn native processes or call code through `node`.

    dream.stop();
    Ok(())
}
```

The headless profile runs one scheduler on a dedicated thread. It does not
start distribution, EPMD, signal handling, or a full OTP boot sequence.

Only one `Dream` may run in a process at a time. Starting a second instance
returns `BootError::AlreadyRunning`. The host binary must use
`panic = "unwind"`; `Dream::start` rejects `panic = "abort"` because native
panic isolation depends on unwinding.

## Make BEAM modules available

A bare headless VM has an empty code path. Add OTP-style library directories
with `erl_libs` before calling Erlang or Elixir modules:

```rust,no_run
use dreamvm_native::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dream = Dream::start(
        DreamConfig::headless().erl_libs("/usr/lib/erlang/lib"),
    )?;

    let total: i64 = dream
        .node()
        .eval_blocking("lists", "sum", &[vec![1_i64, 2, 3]])?;
    assert_eq!(total, 6);

    dream.stop();
    Ok(())
}
```

Each entry follows the `ERL_LIBS` layout and contains application directories
with `ebin` children. DREAM does not currently bundle these libraries for the
embedding API.

Adding a code path makes modules loadable; it does not boot the OTP application
controller or start applications. Elixir features that depend on a normal
application boot are therefore not available in the headless profile yet.

## Runtime ownership

By default DREAM creates and owns a Tokio runtime for async BIF work and native
service tasks. It shuts that runtime down when `Dream` is dropped.

An async host can lend DREAM an existing runtime. This mode requires a direct
Tokio dependency compatible with the version used by DREAM; the SDK does not
re-export Tokio.

```rust,no_run
use dreamvm_native::prelude::*;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dream = Dream::start(
        DreamConfig::headless().tokio_handle(tokio::runtime::Handle::current()),
    )?;

    // The lent runtime must outlive `dream`.
    dream.stop();
    Ok(())
}
```

DREAM never shuts down a lent runtime. The host must keep it alive until after
the VM stops.

## Thread-tier limit

`DreamConfig::thread_ceiling(n)` limits concurrent
`Node::spawn_process(ProcessSpec::thread(...))` processes. A spawn beyond the
limit returns `SpawnProcessError::PoolSaturated` instead of creating an
unbounded number of OS threads.

## Shutdown

`Dream::stop` performs a bounded application shutdown. It applies the kernel
`shutdown_func` hook, honors kernel `shutdown_timeout` unless the host supplied
`DreamConfig::shutdown_timeout`, sends `shutdown` to registered application
masters, and drives the scheduler until it quiesces or the deadline expires.
It returns `ShutdownOutcome::Drained` or `ShutdownOutcome::TimedOut`, then joins
the scheduler thread and releases a DREAM-owned Tokio runtime.
`ShutdownOutcome::SchedulerStopped` means the scheduler ended before it could
acknowledge the shutdown request; callers should treat it as an unclean stop.

The default deadline is five seconds. Configure it explicitly when the host has
a tighter shutdown budget:

```rust
use std::time::Duration;
use dreamvm_native::prelude::*;

let dream = Dream::start(
    DreamConfig::headless().shutdown_timeout(Duration::from_secs(2)),
)?;
// ...
let outcome = dream.stop();
```

Dropping `Dream` remains an immediate teardown fallback. It joins the scheduler
thread but does not run the graceful drain. Call `stop` when application-master
shutdown and kernel hooks matter. Detached or unsupervised processes are not
part of the application-master drain, and a timeout explicitly abandons any
remaining work.

## Current limits

- Headless, single-node operation only. There is no embedded distributed-node
  profile yet.
- One VM per host process.
- External OTP/Elixir library directories are required for BEAM code.
- Adding libraries does not start OTP or Elixir applications.
- Shutdown drains registered application masters; detached processes remain the
  host application's responsibility.
- Embedded idle memory, binary-size, and CPU costs do not yet have a maintained
  release measurement.

The
[embedding integration tests](../../crates/dreamvm-host-runtime/tests/embed_runtime_compile.rs)
cover the full Rust-to-Erlang-to-Rust round trip, runtime compilation, and
compiler error propagation.
