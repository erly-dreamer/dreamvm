# Embed DREAM in a Rust application

Use `Dream` when a Rust application should own a persistent local VM or a
native DREAM process system. `Dream` owns the scheduler lifecycle.
`Dream::node()` returns the cloneable handle used by host threads and tasks to
spawn processes, send messages, make calls, and, in a BEAM-capable build,
evaluate modules.

## Choose the runtime capability

The default SDK includes the BEAM engine:

```toml
[dependencies]
dreamvm-native = { path = "../dreamvm/crates/dreamvm-native" }
```

For a Rust-only application, keep the process model without linking the BEAM
engine:

```toml
[dependencies]
dreamvm-native = {
  path = "../dreamvm/crates/dreamvm-native",
  default-features = false,
  features = ["native-processes"]
}
```

Both modes expose `Dream`, `DreamConfig`, `Node`, native process homes,
supervision, process introspection, and bounded shutdown. The default `beam`
feature additionally exposes code loading and evaluation, runtime bundles,
the BEAM environment, imports, BIF authoring, and BEAM-facing native child
registration.

DREAM's crates are not published to crates.io yet, so current applications use
source or path dependencies.

## Start and stop

```rust,no_run
use dreamvm_native::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dream = Dream::start(DreamConfig::new())?;
    let node = dream.node().clone();

    // Spawn native processes or make calls through `node`.
    drop(node);

    match dream.stop() {
        ShutdownOutcome::Drained => Ok(()),
        outcome => Err(std::io::Error::other(format!(
            "DREAM stopped without a clean drain: {outcome:?}"
        ))
        .into()),
    }
}
```

With the `native-processes` feature, `DreamConfig::new()` starts the Rust
process kernel. With the default `beam` feature, it starts a local VM with an
empty code path and a minimal empty runtime bundle. A bare configuration does
not discover a host OTP installation, start distribution or EPMD, install
signal handlers, or start an OTP application controller.

`Dream::stop` consumes the VM, performs a bounded drain, and joins its
scheduler thread. See [Shut down explicitly](#shut-down-explicitly) for the
limits of that drain.

## Add BEAM modules during development

This section requires the default `beam` feature.

`DreamConfig::erl_libs` accepts an `ERL_LIBS`-style, colon-separated set of
library directories. Each directory contains application directories with
`ebin` children:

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

This mode depends on the files remaining installed on the host. It is useful
for local development and tests. Use an immutable runtime bundle or
[`dreamvm build`](07-assembly.md) when the executable must carry its code.

Adding modules to the code path does not start the applications that own them.
Name the application when the VM should boot it before returning:

```rust,no_run
use dreamvm_native::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dream = Dream::start(
        DreamConfig::new()
            .erl_libs("/usr/lib/erlang/lib:/usr/lib/elixir/lib")
            .start_application("elixir"),
    )?;

    let modules: OwnedTerm = dream.node().eval_blocking(
        "Elixir.Code",
        "compile_string",
        &["defmodule Sample do\n  def answer, do: 42\nend".to_owned()],
    )?;
    drop(modules);
    let _ = dream.stop();
    Ok(())
}
```

`start_application` uses OTP's `application:ensure_all_started/1`, so declared
dependencies start first. Repeated calls retain the first requested order.

## Install immutable runtime contents

`RuntimeBundle` selects the code carried by one BEAM-capable VM:

| Constructor | Contents and embedded startup |
| --- | --- |
| `RuntimeBundle::minimal(applications)` | Application archives without bundled OTP or Elixir; load-only by default |
| `RuntimeBundle::otp(otp, applications)` | OTP plus application archives; starts `kernel` and `stdlib` |
| `RuntimeBundle::elixir(otp, elixir, applications)` | OTP, Elixir, and application archives; also starts `elixir` |

The selection belongs to `DreamConfig`; it is not process-global. Cloned
bundles share immutable archive bytes.

```rust,no_run
use dreamvm_native::prelude::*;

fn config(
    otp_zip: &'static [u8],
    application_zip: &'static [u8],
) -> Result<DreamConfig, Box<dyn std::error::Error>> {
    let application = EmbeddedApplication::from_zip_bytes(
        "my_app",
        "1.2.3",
        application_zip,
    )?;
    let applications = ApplicationBundle::new([application])?;
    let runtime = RuntimeBundle::otp(otp_zip, applications)?;
    Ok(DreamConfig::new()
        .runtime_bundle(runtime)
        .start_application("my_app"))
}
```

Use archives produced by DREAM's assembly tooling. An
`EmbeddedApplication` validates its generated index, `.app` identity, paths,
sizes, modes, and payload hashes before it can enter an `ApplicationBundle`.
`RuntimeBundle::otp` and `RuntimeBundle::elixir` reject unreadable runtime
ZIPs, unsafe or duplicate paths, non-file entries, and archives without a
`lib/<application>/ebin/<file>` payload.

`Dream::start` runs the selected profile's base applications through the real
OTP application controller before returning. Additional application archives
remain loadable but stopped until `start_application` names them. This keeps
library-only dependencies available without assuming that every bundled
application should run.

## Configure the BEAM environment

This section requires the default `beam` feature.

The default BEAM environment is a one-time snapshot taken when `Dream::start`
runs. Select an empty environment or a complete replacement when the VM should
not inherit the host environment:

```rust
use dreamvm_native::prelude::*;

let environment = BeamEnvironment::from_pairs([
    ("APP_MODE", "test"),
    ("LANG", "C"),
])?;
let config = DreamConfig::new().beam_environment(environment);
# Ok::<(), BeamEnvironmentError>(())
```

The available sources are:

- `BeamEnvironment::host_snapshot()`, which is the default;
- `BeamEnvironment::empty()`; and
- `BeamEnvironment::from_pairs(...)`, a complete replacement where the last
  duplicate key wins.

BEAM `os:getenv`, `os:putenv`, and `os:unsetenv` operate on the VM-owned copy.
Programs launched through BEAM ports or `os:cmd` inherit its current contents.
Direct Rust code and native libraries that call `std::env` still see the host
process environment. VM mutations do not change it.

On Unix, the environment preserves native strings byte-for-byte, including
values that are not valid UTF-8.

## Lend DREAM a Tokio runtime

By default, each `Dream` creates and owns a Tokio runtime for async native
processes and VM work. An async host can lend its current runtime with
`DreamConfig::tokio_handle`. The host needs its own Tokio dependency because
`dreamvm-native` does not re-export Tokio.

Starting and stopping a VM are synchronous operations. Move them to the
blocking pool in latency-sensitive async code, especially when DREAM work runs
on the lent runtime:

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
    // Use async Node operations here. Move Node::*_blocking calls to
    // spawn_blocking as well.
    drop(node);

    let outcome = tokio::task::spawn_blocking(move || dream.stop()).await?;
    assert_eq!(outcome, ShutdownOutcome::Drained);
    Ok(())
}
```

The lent runtime must outlive every VM using it. DREAM never shuts it down.
Multiple VMs may borrow the same handle; stopping one leaves the runtime and
the other VMs running.

## Run multiple local VMs

Multiple `Dream` instances can run concurrently in one process. Each has its
own scheduler, process table, VM services, shutdown state, and, for a
BEAM-capable build, code path, application controller, and BEAM environment.

Local pid values can collide between these VMs. Keep the `ProcessHandle`
returned by a spawn and use it for calls and sends. The handle remembers its
VM, so another VM's `Node` rejects it before delivery. `handle.pid()` remains
available when a protocol or diagnostic needs the canonical BEAM pid.
`node.bind_pid(pid)` asserts that a raw pid belongs to that node; it does not
look up whether the process is alive.

Coexistence is not clustering. Embedded VMs have no configured node names,
distribution listeners, or EPMD clients. They also share one address space,
allocator, native code image, and process-wide host facilities. Use separate
OS processes or containers when crash, memory, or hostile-tenant isolation
matters.

## Bound blocking process homes

`DreamConfig::thread_ceiling(n)` limits concurrent `ProcessSpec::thread`
processes. A spawn beyond the limit returns
`SpawnProcessError::PoolSaturated`; it is not queued. The default is 128 per
`Dream`.

The limit does not apply to Tokio tasks, scheduler fibers, or Tokio's own
blocking pool.

## Shut down explicitly

`Dream::stop` waits synchronously for bounded scheduler work and joins the
scheduler thread. In a BEAM-capable VM it first applies the kernel shutdown
hook, if configured, and sends `shutdown` to registered application masters.
Detached and unsupervised processes are outside that application-master
contract.

The default deadline is five seconds. A positive kernel `shutdown_timeout` is
used when the host did not set a deadline. An embedder can own the overall
budget directly:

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

Dropping `Dream` joins the scheduler thread but skips the graceful kernel and
application-master drain. The final binary must use `panic = "unwind"`;
`Dream::start` returns `BootError::PanicAbort` for an aborting panic strategy.

## Current limits

- Embedded configuration is local-only and does not configure distribution or
  EPMD.
- Filesystem code paths and minimal bundles are load-only unless
  `start_application` names an application.
- Embedded application startup supports runtime profiles and ordered
  `ensure_all_started` requests, not arbitrary release boot scripts.
- Multiple VMs in one process are not security sandboxes or independent crash
  domains.
- Graceful shutdown does not promise termination callbacks for arbitrary
  detached work.
- Embedded idle memory, executable-size, and CPU costs do not yet have
  maintained release measurements.

See [Known limitations](../known-limitations.md) for the broader runtime list
and [Process homes](01-tiers.md) for the native execution choices.
