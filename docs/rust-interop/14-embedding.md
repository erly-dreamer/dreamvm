# Embed DREAM in a Rust application

Use `Dream` when a Rust application should own a persistent local VM. `Dream`
owns the scheduler lifecycle, and its cloneable `Node` handle is how host
threads and tasks spawn processes, send messages, and call BEAM code.

## Start and stop a local VM

Add `dreamvm-native` to the host application, then start with an empty runtime:

```rust,no_run
use dreamvm_native::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dream = Dream::start(DreamConfig::new())?;
    let node = dream.node().clone();

    // Spawn native processes or call code through `node`.

    match dream.stop() {
        ShutdownOutcome::Drained => Ok(()),
        outcome => Err(std::io::Error::other(format!(
            "DREAM stopped without a clean drain: {outcome:?}"
        ))
        .into()),
    }
}
```

`DreamConfig::new()` starts one scheduler on a dedicated thread. Its code path
contains no BEAM modules, so this configuration is for native processes and
self-contained runtime facilities. It does not start distribution, EPMD, a
shell, signal handlers, a boot script, or the OTP application controller.

`Dream::stop` consumes the VM, performs a bounded graceful drain, and joins the
scheduler thread. See [Shut down explicitly](#shut-down-explicitly) for the
deadline and fallback behavior.

## Choose the production or test facade

Several types can execute DREAM code, but they serve different callers:

| Type | Use it for | Lifetime |
| --- | --- | --- |
| `dreamvm_native::Dream` | Embedding in an application | Persistent scheduler until `stop` or drop |
| `dreamvm_test::Vm` | Isolated module calls and codec assertions | No live scheduler or mailbox between calls |
| `dreamvm_test::LiveVm` | Tests involving persistent processes and message delivery | Persistent test VM with a sink and `drain` barrier |
| `dreamvm_host_runtime::SchedulerRuntime` | Runtime integration around an already-built `Scheduler` | Lower-level scheduler owner |

Application code should normally use `Dream`. `Vm` and `LiveVm` are test
facades; `LiveVm::with_otp()` and `LiveVm::with_elixir()` discover local
toolchains for tests rather than defining an application deployment. Use
`SchedulerRuntime` only when integrating DREAM itself or starting from a
manually seeded scheduler.

## Add BEAM code

A VM can load modules from loose OTP-style library directories, an immutable
runtime bundle, or both. Adding code makes modules resolvable on first use. It
does not start the applications those modules belong to.

### Use installed libraries during development

`erl_libs` accepts a colon-separated list of library directories. Each
directory contains application directories with `ebin` children, following the
ordinary `ERL_LIBS` layout:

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

    let _ = dream.stop();
    Ok(())
}
```

This path depends on those files remaining installed on the host. Use the
[assembly workflow](07-assembly.md) when the executable must carry its runtime
and applications.

### Install an immutable runtime bundle

`RuntimeBundle` selects the code carried by one VM:

| Constructor | Bundled contents |
| --- | --- |
| `RuntimeBundle::minimal(applications)` | Application payloads only |
| `RuntimeBundle::otp(otp, applications)` | OTP plus application payloads |
| `RuntimeBundle::elixir(otp, elixir, applications)` | OTP, Elixir, and application payloads |

The runtime selection and code path belong to the `DreamConfig`; there is no
process-global selected profile. Cloned bundles share immutable archive bytes.

An application archive is validated when it becomes an
`EmbeddedApplication`, including its generated index, `.app` identity, sizes,
and hashes:

```rust,no_run
use dreamvm_native::prelude::*;

fn config() -> Result<DreamConfig, Box<dyn std::error::Error>> {
    let app = EmbeddedApplication::from_zip_bytes(
        "my_app",
        "1.2.3",
        include_bytes!("application.zip").as_slice(),
    )?;
    let applications = ApplicationBundle::new([app])?;
    let runtime = RuntimeBundle::otp(
        include_bytes!("otp.zip").as_slice(),
        applications,
    )?;
    Ok(DreamConfig::new().runtime_bundle(runtime))
}
```

Use runtime ZIPs produced by DREAM's assembly tooling. `RuntimeBundle::otp`
and `RuntimeBundle::elixir` validate every runtime archive before returning:
the ZIP must be readable, its entries must be normalized unique file paths,
and it must contain the `lib/<application>/ebin/<file>` layout installed on the
VM code path. Invalid OTP and Elixir archives are distinguished by
`RuntimeBundleError` and their `RuntimeArchiveError` source.

An OTP or Elixir profile still does not run a boot script or start the
application controller. Calls that depend only on loadable modules work. Calls
that require application-owned state, such as `Code.compile_string/1` before
the Elixir application starts, do not.

## Configure the BEAM environment

The default environment is a one-time snapshot taken when `Dream::start`
runs. BEAM mutations then affect only that VM and programs launched through
BEAM ports or `os:cmd`:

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

Choose one source:

- `BeamEnvironment::host_snapshot()` copies the host's native environment at
  VM startup and is the default. Unix entries that are not valid UTF-8 are
  retained byte-for-byte.
- `BeamEnvironment::empty()` starts with no variables.
- `BeamEnvironment::from_pairs(...)` installs a complete replacement. It does
  not merge with the host snapshot, and the last duplicate key wins.

Direct Rust code and NIFs that use `std::env` still see the process environment.
BEAM `os:putenv` and `os:unsetenv` do not mutate it. On Unix, `os:env/0`
reports an invalid UTF-8 native string as one charlist integer per byte, and
programs launched by the VM receive the original bytes. This is the same
fallback OTP uses.

## Choose Tokio runtime ownership

By default, each `Dream` creates a Tokio runtime for native service tasks and
asynchronous VM work. Stopping that VM releases only its owned runtime.

An async application can lend DREAM an existing runtime with
`DreamConfig::tokio_handle`. The host needs a direct Tokio dependency because
the SDK does not re-export Tokio. The runtime must remain alive until every VM
borrowing it has stopped.

Starting and stopping `Dream` are synchronous operations. In latency-sensitive
async code, and especially when DREAM tasks run on the lent runtime, move those
operations to Tokio's blocking pool:

```rust,no_run
use dreamvm_native::prelude::*;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let handle = tokio::runtime::Handle::current();
    let dream = tokio::task::spawn_blocking(move || {
        Dream::start(DreamConfig::new().tokio_handle(handle))
    })
    .await??;

    let node = dream.node().clone();
    // Use async Node operations here. Move *_blocking calls to spawn_blocking.
    drop(node);

    let outcome = tokio::task::spawn_blocking(move || dream.stop()).await?;
    assert_eq!(outcome, ShutdownOutcome::Drained);
    Ok(())
}
```

DREAM never shuts down a lent runtime. Multiple VMs may borrow the same handle;
stopping one leaves the runtime and its sibling VMs running. Do not call
`Node::*_blocking` methods on a Tokio worker thread.

## Run more than one local VM

Multiple `Dream` instances can run concurrently. Each instance owns its
scheduler thread, process table, code path, environment, VM services, and
shutdown state. An instance that does not borrow Tokio also owns its own Tokio
runtime.

Local pid values can collide across these independent VMs. Keep the
`ProcessHandle` returned by `Node::spawn_*` and call or send through it. The
handle remembers which VM created it, so passing it to another VM's `Node` is
rejected before delivery. Use `handle.pid()` only when a protocol or diagnostic
needs the canonical BEAM pid. `node.bind_pid(pid)` is an explicit assertion
that a raw pid belongs to that node; it does not perform a liveness lookup.

Coexistence is not clustering. Embedded VMs have no node names, EPMD clients,
distribution listeners, or links between them. They also share one OS process,
address space, native code image, and process-level facilities such as the
tracing subscriber. Use separate processes or containers when process-crash,
memory, or hostile-tenant isolation matters.

## Limit blocking process homes

`DreamConfig::thread_ceiling(n)` limits concurrent
`ProcessSpec::thread(...)` processes. A spawn beyond the limit returns
`SpawnProcessError::PoolSaturated`; it is not queued and does not create an
unbounded fallback thread. The default ceiling is 128 per `Dream` instance.

This limit applies to thread-home processes, not Tokio tasks, scheduler fibers,
or Tokio's own blocking pool.

## Shut down explicitly

`Dream::stop` performs these operations synchronously:

- apply a configured kernel `shutdown_func`, if present;
- send `shutdown` to registered application masters;
- drive runnable work until it drains or the deadline expires;
- join the scheduler thread; and
- release a DREAM-owned Tokio runtime, or leave a lent runtime alone.

The default deadline is five seconds. A positive kernel `shutdown_timeout` is
used when the host did not set an explicit deadline. Configure the overall
budget directly when the host owns shutdown policy:

```rust
use std::time::Duration;
use dreamvm_native::prelude::*;

let dream = Dream::start(
    DreamConfig::new().shutdown_timeout(Duration::from_secs(2)),
)?;
let outcome = dream.stop();
# Ok::<(), Box<dyn std::error::Error>>(())
```

`ShutdownOutcome::Drained` means the bounded scheduler work completed.
`TimedOut` means remaining work was abandoned. `SchedulerStopped` means the
scheduler ended before acknowledging the request.

Dropping `Dream` is an immediate teardown fallback. It joins the scheduler
thread but does not run kernel hooks or the application-master drain. Detached
and unsupervised processes are outside the graceful application-master
contract even when `stop` succeeds.

The host binary must use `panic = "unwind"`. `Dream::start` returns
`BootError::PanicAbort` under `panic = "abort"` because native panic isolation
depends on unwinding.

## Current limits

- `DreamConfig` creates local, non-distributed VMs. Embedded distribution and
  in-process cluster composition are not available yet.
- Runtime profiles make code available but do not boot OTP or Elixir
  applications.
- Coexisting VMs share the host process and are not security sandboxes.
- Runtime ZIP constructors do not yet validate their input bytes.
- Graceful shutdown covers registered application masters, not arbitrary
  detached work.
- Embedded idle memory, binary-size, and CPU costs do not yet have maintained
  release measurements.

The public embedding behavior is exercised by the
[`embed_gateway`](../../crates/dreamvm-host-runtime/tests/embed_gateway.rs),
[`application_bundle_embed`](../../crates/dreamvm-host-runtime/tests/application_bundle_embed.rs),
[`environment_config`](../../crates/dreamvm-host-runtime/tests/environment_config.rs),
[`process_handle_isolation`](../../crates/dreamvm-host-runtime/tests/process_handle_isolation.rs),
and
[`scheduler_runtime_shutdown`](../../crates/dreamvm-host-runtime/tests/scheduler_runtime_shutdown.rs)
tests.
