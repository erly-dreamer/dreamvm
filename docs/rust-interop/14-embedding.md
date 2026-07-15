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
use std::time::Duration;
use dreamvm_native::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dream = Dream::start_blocking(DreamConfig::new())?;
    let node = dream.node().clone();

    // Spawn native processes or make calls through `node`.
    drop(node);

    match dream.stop_blocking() {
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

`DreamConfig::library_dir` accepts an OTP-style library directory. Each one
contains application directories with `ebin` children:

```rust,no_run
use dreamvm_native::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dream = Dream::start_blocking(
        DreamConfig::new().library_dir("/usr/lib/erlang/lib"),
    )?;

    let total: i64 = dream
        .node()
        .eval_blocking(
            "lists",
            "sum",
            &[vec![1_i64, 2, 3]],
            Duration::from_secs(2),
        )?;
    assert_eq!(total, 6);

    assert_eq!(dream.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

This mode depends on the files remaining installed on the host. It is useful
for local development and tests. Use an immutable runtime bundle or
[`dreamvm build`](07-assembly.md) when the executable must carry its code.

Small Erlang modules can be compiled directly into a running VM. This is handy
for generated rules, test protocols, and other source that does not need
`-include` files or `epp` macros:

```rust,no_run
use std::time::Duration;
use dreamvm_native::prelude::*;
use dreamvm_native::process::CompileError;

const SOURCE: &str = r#"
-module(example_rules).
-export([discount/1]).
discount(Total) when Total >= 100 -> 10;
discount(_) -> 0.
"#;

async fn install_rules(node: &Node) -> Result<(), CompileError> {
    let module = node
        .compile_and_load(SOURCE, Duration::from_secs(5))
        .await?;
    assert_eq!(module, "example_rules");
    Ok(())
}
```

The timeout covers scanning, parsing, compilation, and loading. Cancelling the
future stops the active compiler runner, but it cannot undo stages that already
completed. If cancellation races with the final load, the module may already be
installed. `CompileError::Compiler` retains OTP's error and warning terms.

On an ordinary OS thread, use `compile_and_load_blocking` with the same explicit
pipeline timeout. It panics if called from a Tokio task. Both methods run OTP's
compiler modules inside DREAM; they do not invoke `erlc` or start another VM. The
[interop testing example](../../examples/interop-testing/) uses this path for a
small module created during a test.

Adding modules to the code path does not start the applications that own them.
Name the application when the VM should boot it before returning:

```rust,no_run
use std::time::Duration;
use dreamvm_native::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dream = Dream::start_blocking(
        DreamConfig::new()
            .library_dirs([
                "/usr/lib/erlang/lib",
                "/usr/lib/elixir/lib",
            ])
            .start_application("elixir"),
    )?;

    let modules: OwnedTerm = dream.node().eval_blocking(
        "Elixir.Code",
        "compile_string",
        &["defmodule Sample do\n  def answer, do: 42\nend".to_owned()],
        Duration::from_secs(10),
    )?;
    drop(modules);
    assert_eq!(dream.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

`start_application` uses OTP's `application:ensure_all_started/1`, so declared
dependencies start first. Repeated calls retain the first requested order.

The checked [embedded Elixir example](../../examples/embedded-elixir/) takes
this filesystem-backed development path through a complete application. It
compiles the same Elixir module twice, calls a typed Rust service from both
generations, and runs with either a DREAM-owned or host-lent Tokio runtime.

When a host already receives an `ERL_LIBS` environment value,
`DreamConfig::erl_libs` can parse that platform-separated string. Prefer the
typed path builders in ordinary Rust code.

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
use dreamvm_native::embed::{ApplicationBundle, EmbeddedApplication, RuntimeBundle};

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

A Rust-owned Cargo project can create the application archive in `build.rs`
with `dreamvm-build::pack_application`. The helper accepts an already-compiled
OTP application directory containing `ebin` and optional `priv`, and uses the
same deterministic format and runtime validator as `dreamvm build`. The
[embedded rules example](../../examples/embedded-rules/) compiles with `erlc`,
embeds the resulting archive with `include_bytes!`, and proves that only the
copied executable is needed at runtime.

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
use dreamvm_native::embed::{BeamEnvironment, BeamEnvironmentError};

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

## Let BEAM code start bundled tools

Mix aliases and tasks usually stay inside their current VM. Some tasks and
dependencies start another `mix`, `elixir`, `erl`, or build tool process. A
self-contained application should route DREAM's language tools back through
its own executable instead of depending on the host `PATH`.

Add `dreamvm-cli` beside the SDK when the application carries DREAM's command
launchers, then dispatch compatibility names before parsing the application's
ordinary arguments:

```rust,no_run
use std::process::ExitCode;

use dreamvm_cli::{ApplicationBundle, RuntimeProfile};
use dreamvm_native::prelude::*;

fn main() -> ExitCode {
    let bundle = dreamvm_cli::compiled_runtime_bundle(
        RuntimeProfile::Elixir,
        ApplicationBundle::empty(),
    )
    .expect("the selected profile is compiled into this application");

    if let Some(exit) =
        dreamvm_cli::dispatch_compat_tool_with_bundle(&bundle)
    {
        return exit;
    }

    let policy = ChildCommandPolicy::current_executable();
    let dream = Dream::start_blocking(
        DreamConfig::new()
            .runtime_bundle(bundle)
            .beam_environment(BeamEnvironment::empty())
            .child_commands(policy),
    )
    .expect("DREAM should start");

    // Run the Rust application. System.cmd("mix", ...) inside this VM now
    // starts the bundled Mix launcher even when the host has no Mix install.
    match dream.stop_blocking() {
        ShutdownOutcome::Drained => ExitCode::SUCCESS,
        outcome => {
            eprintln!("DREAM stopped without draining: {outcome:?}");
            ExitCode::FAILURE
        }
    }
}
```

`ChildCommandPolicy::current_executable()` selects DREAM's `erl`, Erlang tool,
Elixir, IEx, and Mix basenames. Add an application-owned name with
`with_current_executable("rebar3")` or a similar basename, then handle that
argv-zero name in the application's `main`. DREAM cannot infer the behavior of
an application-specific command.

The policy changes only the selected VM's environment. It creates a private
command directory for that `Dream`, prepends it to the VM's `PATH`, and creates
a private writable `HOME` only when the configured environment has none. It
does not mutate Rust's process environment, and two local VMs receive distinct
directories. An empty policy is a no-op.

This handles child-process re-entry, including `System.cmd("mix", ...)` from a
Mix alias. It does not package arbitrary external programs. A task that calls
`git`, `make`, a native compiler, or a shell still needs that executable in the
VM environment or a separate application policy.

## Lend DREAM a Tokio runtime

By default, each `Dream` creates and owns a Tokio runtime for async native
processes and VM work. An async host can lend its current runtime with
`DreamConfig::tokio_handle`. The host needs its own Tokio dependency because
`dreamvm-native` does not re-export Tokio.

Start, spawn, and stop operations have async forms for Tokio applications:

```rust,no_run
use dreamvm_native::prelude::*;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dream = Dream::start(
        DreamConfig::new().tokio_handle(tokio::runtime::Handle::current()),
    )
    .await?;

    let node = dream.node().clone();
    // Async Node spawn, call, and send operations can be awaited directly.
    drop(node);

    let outcome = dream.stop().await;
    assert_eq!(outcome, ShutdownOutcome::Drained);
    Ok(())
}
```

The lent runtime must outlive every VM using it. DREAM never shuts it down.
Multiple VMs may borrow the same handle; stopping one leaves the runtime and
the other VMs running.

The checked [Tokio-host example](../../examples/tokio-host/) adds a typed
service and awaited call to this lifecycle against a native-only VM. The
[embedded Elixir example](../../examples/embedded-elixir/) checks the same
ownership choice while the VM boots Elixir and reloads live code.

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

Independent `Dream` values do not connect merely because they coexist. Give one
VM a distribution identity with `DreamConfig::named_node`, or declare an
in-process full mesh explicitly:

```rust,no_run
use dreamvm_native::prelude::*;
use dreamvm_native::embed::{LocalCluster, LocalClusterConfig};

let cluster = LocalCluster::start_blocking(
    LocalClusterConfig::new("development-cookie")
        .node("alpha@127.0.0.1", DreamConfig::new())
        .node("beta@127.0.0.1", DreamConfig::new()),
)?;

let alpha = cluster.node("alpha@127.0.0.1").expect("declared member");
// Use `alpha` like any other VM-scoped `Node` handle.
let _ = alpha;

let outcomes = cluster.stop_blocking();
assert!(outcomes
    .iter()
    .all(|(_, outcome)| *outcome == ShutdownOutcome::Drained));
# Ok::<(), Box<dyn std::error::Error>>(())
```

The cluster root owns one private EPMD and Tokio runtime by default. Use
`LocalClusterConfig::tokio_handle` to borrow a host runtime, or `epmd` to select
an external service. Membership declares a full mesh which is verified before
startup returns. The facade does not add dynamic membership or periodic
reconnect policy.

Clustered VMs still share one address space, allocator, native code image, and
process-wide host facilities. Use separate OS processes or containers when
crash, memory, or hostile-tenant isolation matters. A local cluster does not
migrate workloads between VMs.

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

let dream = Dream::start_blocking(
    DreamConfig::new().shutdown_timeout(Duration::from_secs(2)),
)?;
let outcome = dream.stop_blocking();
assert_eq!(outcome, ShutdownOutcome::Drained);
# Ok::<(), Box<dyn std::error::Error>>(())
```

`ShutdownOutcome::Drained` means the bounded scheduler work completed.
`TimedOut` means remaining work was abandoned. `SchedulerStopped` means the
scheduler ended before acknowledging the request.

Dropping `Dream` joins the scheduler thread but skips the graceful kernel and
application-master drain. The final binary must use `panic = "unwind"`;
`Dream::start` returns `BootError::PanicAbort` for an aborting panic strategy.

## Current limits

- Named embedded nodes and fixed in-process full-mesh clusters configure
  distribution and EPMD explicitly; dynamic membership, discovery, and
  automatic reconnect are not implemented.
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
