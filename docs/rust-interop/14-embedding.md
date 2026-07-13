# Embedding DREAM in a Rust program

`Dream` runs the VM inside a Rust application and gives the application a
cloneable `Node` handle. The application decides whether to expose a service,
its own command-line interface, DREAM's reusable command helpers, or no command
interface at all.

## Start DREAM

```rust,no_run
use dreamvm_native::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dream = Dream::start(DreamConfig::new())?;
    let node = dream.node().clone();

    // Spawn native processes or call code through `node`.

    dream.stop();
    Ok(())
}
```

The default configuration runs one local scheduler on a dedicated thread with
an empty BEAM code path. It does not start distribution, EPMD, signal handling,
or a full OTP boot sequence.

## Address spawned processes

`Node::spawn_gen_server`, `spawn_typed_gen_server`, and `spawn_process` return a
`ProcessHandle`. Prefer `handle.call(...)`, `handle.call_blocking(...)`, and
`handle.send(...)` for off-VM work. The handle binds its canonical BEAM pid to
the DREAM instance that created it, so equal `nonode@nohost` pid values from
independent VMs cannot be confused.

Use `handle.pid()` when a protocol or log needs the canonical pid. The handle
also implements `Encode`, so embedding it in a typed request produces the same
BEAM pid term. If a raw pid arrives from a trusted external source,
`node.bind_pid(pid)` explicitly binds subsequent routing to that `Node`.
Registered names remain accepted directly; global and via names use
`NodeDest::global(...)` and `NodeDest::via(...)`.

An application may run multiple `Dream` instances concurrently. Each instance
owns its scheduler, VM services, process table, code path, environment, and
shutdown lifecycle. Their local `nonode@nohost` pid values may be equal, so use
the VM-scoped `ProcessHandle` returned by spawn operations for host-side
routing.

Coexistence is not clustering. Embedded configuration does not install node
names, distribution, EPMD, or links between the VMs. The instances also remain
inside one OS process and therefore share its allocator, address space, native
code, tracing subscriber, atom identity table, CPU topology, terminal, and OS
signal source. Use separate processes or containers when those shared failure
domains are unacceptable.

The host binary must use `panic = "unwind"`; `Dream::start` rejects
`panic = "abort"` because native panic isolation depends on unwinding.

## Make BEAM modules available

Add OTP-style library directories with `erl_libs` before calling Erlang or
Elixir modules:

```rust,no_run
use dreamvm_native::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dream = Dream::start(
        DreamConfig::new().erl_libs("/usr/lib/erlang/lib"),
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
with `ebin` children. A host can instead carry the canonical archive emitted by
DREAM's assembly tooling, using only the SDK facade:

```rust,no_run
use dreamvm_native::prelude::*;

fn config() -> Result<DreamConfig, ApplicationBundleError> {
    let application = EmbeddedApplication::from_zip_bytes(
        "my_app",
        "1.2.3",
        include_bytes!("application.zip").as_slice(),
    )?;
    let applications = ApplicationBundle::new([application])?;
    let bundle = RuntimeBundle::otp(include_bytes!("otp.zip").as_slice(), applications);
    Ok(DreamConfig::new().runtime_bundle(bundle))
}
```

`RuntimeBundle::minimal(applications)`, `RuntimeBundle::otp(...)`, and
`RuntimeBundle::elixir(...)` are the same immutable profile handles consumed by
generated CLI executables. Runtime archives and application payloads belong to
that VM configuration; there is no process-global profile or bundle registry.

Adding a code path makes modules loadable; it does not boot the OTP application
controller or start applications. Features that depend on a normal application
boot are therefore not available yet.

## Configure the BEAM environment

By default, `Dream::start` takes a one-time snapshot of the host process's
Unicode environment. Choose an empty environment for isolation, or provide a
complete deterministic replacement:

```rust
use dreamvm_native::prelude::*;

fn config() -> Result<DreamConfig, BeamEnvironmentError> {
    let environment = BeamEnvironment::from_pairs([
        ("APP_MODE", "test"),
        ("LANG", "C"),
    ])?;
    Ok(DreamConfig::new().beam_environment(environment))
}
```

The other choices are `BeamEnvironment::host_snapshot()` and
`BeamEnvironment::empty()`. Explicit pairs replace the host snapshot; there is
no implicit merge. Construction rejects keys and values that portable child
process APIs cannot represent.

BEAM `os:getenv`, `os:putenv`, and `os:unsetenv` use the VM-owned copy. Programs
launched through BEAM ports or `os:cmd` inherit its current contents. Direct
Rust code and NIFs that call `std::env` still read the host process environment,
and BEAM mutations do not change it.

The VM environment currently stores Unicode strings. Host snapshot entries
with a non-Unicode key or value are skipped rather than failing VM boot. This
means a child spawned by DREAM may not receive every byte-for-byte entry that a
child spawned directly by the host process would receive.

## Runtime ownership

By default DREAM creates and owns a Tokio runtime for async BIF work and native
service tasks. Each `Dream` owns a separate runtime and shuts down only that
runtime when stopped or dropped.

An async host can lend DREAM an existing runtime. This mode requires a direct
Tokio dependency compatible with the version used by DREAM; the SDK does not
re-export Tokio.

```rust,no_run
use dreamvm_native::prelude::*;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dream = Dream::start(
        DreamConfig::new().tokio_handle(tokio::runtime::Handle::current()),
    )?;

    // The lent runtime must outlive `dream`.
    dream.stop();
    Ok(())
}
```

DREAM never shuts down a lent runtime. The host must keep it alive until after
every borrowing VM stops. Multiple `Dream` instances may borrow the same handle;
stopping one does not stop the shared runtime or sibling VM tasks.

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
    DreamConfig::new().shutdown_timeout(Duration::from_secs(2)),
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

- Embedded operation is currently single-node; distribution is not configured
  through `DreamConfig` yet.
- Coexisting VMs share the host process's memory and failure domain; this is
  lifecycle and state isolation, not a security sandbox.
- Host environment entries that are not Unicode are omitted from the VM copy.
- BEAM code must come from external OTP/Elixir library directories or the
  explicit immutable runtime bundle.
- Adding libraries does not start OTP or Elixir applications.
- Shutdown drains registered application masters; detached processes remain the
  host application's responsibility.
- Embedded idle memory, binary-size, and CPU costs do not yet have a maintained
  release measurement.

The
[embedding integration tests](../../crates/dreamvm-host-runtime/tests/embed_runtime_compile.rs)
cover the full Rust-to-Erlang-to-Rust round trip, runtime compilation, and
compiler error propagation.
