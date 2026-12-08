# Embed DREAM in a Rust application

Add `dreamvm = "0.1"` to your host's Cargo dependencies to start a BEAM VM
from Rust. Your application owns the `Vm` value and decides which code to
load, which host facilities to share, and when to shut down.

- [Construct a VM](#vm-lifecycle-and-vmconfig-constructors) or [diagnose a startup error](#startup-errors-booterror).
- [Load application code](#development-code-paths-inline-erlang-compilation-and-application-boot) or [boot from an archive](#immutable-runtimebundle-archives).
- [Set the child environment and command policy](#isolated-beamenvironment-and-childcommandpolicy) or [restrict scripts](#sandboxed-scripts-and-vmisolate).
- [Lend a Tokio runtime](#lending-a-tokio-runtime-and-running-multiple-local-vms) or [join a distributed cluster](#run-as-a-distributed-node).
- [Set resource limits and OS signals](#resource-ceilings-slice-budgets-arguments-and-os-signals), [share Rust values](#share-rust-values-inside-one-vm), or [stop the VM](#explicit-shutdown-vmstop-and-shutdownerror).

For a working host, follow the [embedding guide](../../guides/start/02-start-from-rust.md) or
try the [examples](../../../examples/README.md). The
[ownership and lifetime concept](../../concepts/ownership-and-lifetime.md)
explains which handles can outlive a process.

## `Vm` lifecycle and `VmConfig` constructors

`Vm` owns one VM instance, its scheduler threads, process table, registered
names, and bounded shutdown. `Vm::node()` returns a cheap, non-owning `Node`
handle; dropping `Node` or `ProcessHandle` neither stops processes nor keeps the
VM alive, and operations on a stopped VM return `VmStopped`.

- `Vm::start(config).await` / `Vm::start_blocking(config)`: boot a VM and
  return `Result<Vm, BootError>`.
- `Vm::stop(self).await` / `Vm::stop_blocking(self)`: stop Rust supervision
  trees, drain bounded scheduler work within `drain_timeout`, and join
  scheduler threads (`ShutdownOutcome::{Drained, TimedOut, Halted { status }}`).
  Dropping `Vm` skips the cooperative drain and proceeds to teardown.
- `Vm::run(config, f).await` / `Vm::run_blocking(config, f)`: scope a VM to one
  closure and guarantee bounded `stop` on both `Ok` and `Err` returns.
  `VmRunError::Boot` means the VM never started; `VmRunError::Shutdown` carries
  the body's output alongside the `ShutdownError`, distinct from
  `ShutdownOutcome::TimedOut` which reports an expired drain:

```rust
use dreamvm::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (result, outcome) = Vm::run_blocking(VmConfig::new(), |node| -> Result<String, String> {
        Ok(node.name().as_str().to_owned())
    })?;
    assert!(result.is_ok());
    assert_eq!(outcome, ShutdownOutcome::Drained);
    Ok(())
}
```

### `VmConfig` code-path and profile builders

- `VmConfig::new()`: starts with an empty code path and minimal empty bundle
  (ready for native Rust processes on `actors` or `full` builds without reading
  host toolchains, starting EPMD, or installing OS signal handlers).
- `VmConfig::from_project() -> Result<VmConfig, ConfigError>` and
  `VmConfig::from_project_dir(start_dir) -> Result<VmConfig, ConfigError>`
  (`config` feature): resolve project configuration, code paths, and
  application settings from `dreamvm.toml` (honoring `DREAMVM_CONFIG`,
  `DREAMVM_PROFILE`, `DREAMVM_PROJECT_LOCKED`, and `DREAMVM_BEAM_LIB_DIRS`).
- `VmConfig::from_project_with_mix_build(build: &MixBuild) -> Result<VmConfig, ConfigError>`
  and
  `VmConfig::from_project_dir_with_mix_build(start_dir, build: &MixBuild) -> Result<VmConfig, ConfigError>`
  (`config` feature): like `from_project` / `from_project_dir`, resolving Mix
  subprojects from `build` ahead of `MIX_ENV`, `MIX_BUILD_PATH`, and default
  Mix entries in `DREAMVM_BEAM_LIB_DIRS`, while keeping rebar3, Gleam,
  `[[project.applications]]`, and non-Mix `DREAMVM_BEAM_LIB_DIRS` entries on
  their existing resolution.
- `VmConfig::with_otp() -> Result<VmConfig, ConfigError>` and
  `VmConfig::with_elixir() -> Result<VmConfig, ConfigError>` (`beam-std`
  feature): resolve OTP (and Elixir) runtimes via `DREAMVM_OTP_ROOT` /
  `DREAMVM_ELIXIR_ROOT`, `[toolchain]` settings, compiled-in embedded bundles,
  or the active toolchain on `PATH`.
- `VmConfig::with_embedded_otp() -> Result<VmConfig, ConfigError>`
  (`embedded-otp` feature) and
  `VmConfig::with_embedded_elixir() -> Result<VmConfig, ConfigError>`
  (`embedded-elixir` feature) use archives compiled into the executable.
  The first bundles OTP, and the second bundles both OTP and Elixir.
- `VmConfig::library_dir(path)`, `runtime_bundle(bundle)`,
  `start_application(name)`, and `start_applications(names)`: configure explicit
  OTP library trees, immutable `RuntimeBundle` archives, and ordered OTP
  application startup.

All `*_blocking` SDK methods run on ordinary OS threads and inside
`tokio::task::spawn_blocking`. Calling a `*_blocking` method directly on a
multi-thread Tokio worker enters `block_in_place` (prefer the async sibling so
sibling tasks on that worker are not stalled); calling one on a current-thread
Tokio runtime, DREAM scheduler thread, or fiber panics.

For temporary task-local `Pid` and mailbox borrowing via `Node::with_process`,
see [Borrow a process on the caller's task](process-homes.md#borrow-a-process-on-the-callers-task-nodewith_process).

## Startup errors (`BootError`)

`BootError` keeps one matchable shape across `actors` and `full` builds:

- `BootError::PanicAbort`: binary was compiled with `panic = "abort"`.
- `BootError::OsSignals`: another `Vm` in this OS process already holds
  `os_signals(true)`.
- `BootError::Runtime { source }`: typed `SchedulerRuntimeError` (scheduler
  thread spawn or node-name failure).
- `BootError::BootPanicked`: unexpected construction panic caught at the boot
  boundary.
- `BootError::HostTaskCancelled` / `BootError::HostTaskPanicked`: async Tokio
  boot task `JoinError`.
- `BootError::Beam(BeamBootError)`: BEAM boot failure classified by
  `BeamBootError::stage()` (`BeamBootStage`) and typed accessors such as
  `as_kernel_application_source()` (`AppKeysLoadError`) and
  `as_application_boot_source()` (`BootExecError`). An embedded support
  module that fails to load stops the boot at `BeamBootStage::RuntimeService`;
  `detail()` names the module and the loader's reason:

```rust
use dreamvm::codec::OwnedTerm;
use dreamvm::embed::{
    BeamBootStage, BootError, BootExecError, SchedulerRuntimeError,
};

fn scheduler_start_error(error: &BootError) -> Option<&SchedulerRuntimeError> {
    match error {
        BootError::Runtime { source } => Some(source),
        _ => None,
    }
}

fn beam_boot_reason(error: &BootError) -> Option<&OwnedTerm> {
    let BootError::Beam(error) = error else {
        return None;
    };
    if error.stage() != BeamBootStage::ApplicationBoot {
        return None;
    };
    match error.as_application_boot_source()? {
        BootExecError::ApplyFailed { reason, .. }
        | BootExecError::KernelProcess { reason, .. } => Some(reason),
        _ => None,
    }
}
```

## Development code paths, inline Erlang compilation, and application boot

Requires `beam-core` (or default `full`).

`VmConfig::library_dir` adds an OTP-layout `lib` directory containing
`<app>/ebin` subdirectories, and `start_application` / `start_applications`
boot `kernel` and `stdlib` followed by each named application via
`application:ensure_all_started/1` (shutting them down in reverse order during
`Vm::stop`). A library directory that does not exist adds nothing, so an
optional library can be absent; one that exists but cannot be read makes the
start fail with a `BootError`. When an application refuses to start, the ones
that started before it are stopped through their own `stop/1` callbacks, as
`Vm::stop` would stop them, before `Vm::start` returns the error:

```rust,no_run
use std::path::Path;
use std::time::Duration;
use dreamvm::prelude::*;

fn eval_with_elixir(otp_lib_dir: &Path, elixir_lib_dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp_lib_dir)
            .library_dir(elixir_lib_dir)
            .start_application("elixir"),
    )?;

    let compiled: OwnedTerm = vm.node().eval_blocking(
        "Elixir.Code",
        "compile_string",
        &["defmodule Sample do\n  def answer, do: 42\nend".to_owned()],
        Duration::from_secs(10),
    )?;
    drop(compiled);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

`Node::compile_and_load` (and `compile_and_load_blocking`) compiles standalone
Erlang forms in-process through OTP's scanner, parser, and compiler (`stdlib`
and `compiler` must be on the code path) under one deadline, returning the
loaded module `Atom` or `CompileError` (`CompileStage`, retaining OTP compiler
diagnostics in `CompileError::Compiler`):

```rust
use std::time::Duration;
use dreamvm::prelude::*;
use dreamvm::process::CompileError;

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
    assert_eq!(module, atom("example_rules"));
    Ok(())
}
```

For test-focused OTP and Elixir VM builders, see
[Testing from Rust](../../guides/testing-and-sim/01-testing-rust-and-beam.md).

Every embedded VM with the BEAM engine (`beam-core` or `full`) loads DREAM's
own BEAM modules at boot: the Erlang modules `dreamvm`, `dreamvm_native`,
`dreamvm_debug`, `dreamvm_sim`, and `dreamvm_grain`, and their Elixir names
`DreamVM`, `DreamVM.Native`, `DreamVM.Debug`, `DreamVM.Sim`, and
`DreamVM.Grain`. Elixir code finds them whichever Elixir installation the VM
uses, including one found by `VmConfig::from_project` or
`VmConfig::with_elixir`.

For an MFA with heterogeneous arguments, pass a Rust tuple directly to
`node.eval::<Reply>(module, function, (first, second), timeout)`. A one-element
argument list is `(value,)`, and an empty argument list is `()`. Borrowed
strings and slices encode before the async call returns its future. The VM
starts the helper when the future is polled. Dropping the future requests
helper termination and discards a late result.

## Immutable `RuntimeBundle` archives

`RuntimeBundle` attaches validated in-memory ZIP archives to one `VmConfig`:

| Constructor | Contents | Started at boot |
| --- | --- | --- |
| `RuntimeBundle::minimal(applications)` | Application archives only | Nothing; load-only unless `start_application` names an app |
| `RuntimeBundle::otp(otp, applications)` | OTP + application archives | `kernel` and `stdlib` |
| `RuntimeBundle::elixir(otp, elixir, applications)` | OTP + Elixir + application archives | `kernel`, `stdlib`, and `elixir` |
| `RuntimeBundle::embedded_otp(applications)` (`embedded-otp` feature) | Compiled-in OTP archive + application archives | `kernel` and `stdlib` |
| `RuntimeBundle::embedded_elixir(applications)` (`embedded-elixir` feature) | Compiled-in OTP and Elixir archives + application archives | `kernel`, `stdlib`, and `elixir` |

```rust
use dreamvm::prelude::*;
use dreamvm::embed::{ApplicationBundle, EmbeddedApplication, RuntimeBundle};

fn config(
    otp_zip: &'static [u8],
    application_zip: &'static [u8],
) -> Result<VmConfig, Box<dyn std::error::Error>> {
    let application = EmbeddedApplication::from_zip_bytes(
        "my_app",
        "1.2.3",
        application_zip,
    )?;
    let applications = ApplicationBundle::new([application])?;
    let runtime = RuntimeBundle::otp(otp_zip, applications)?;
    Ok(VmConfig::new()
        .runtime_bundle(runtime)
        .start_application("my_app"))
}
```

`EmbeddedApplication` and `RuntimeBundle` validate archive structure, `.app`
identities, safe relative paths, sizes, modes, and `lib/<app>/ebin/<file>`
entries before boot. Use [`dreamvm build` or `dreamvm-build`](assembly.md) to
produce deterministic archives.

## Isolated `BeamEnvironment` and `ChildCommandPolicy`

`VmConfig::beam_environment` isolates BEAM `os:getenv`, `os:putenv`,
`os:unsetenv`, ports, and `os:cmd` from Rust's process-global `std::env`
(preserving non-UTF-8 byte strings on Unix):

- `BeamEnvironment::host_snapshot()` (default one-time snapshot at `Vm::start`);
- `BeamEnvironment::empty()`; and
- `BeamEnvironment::from_pairs(...)` (last duplicate key wins).

```rust
use dreamvm::prelude::*;
use dreamvm::embed::{BeamEnvironment, ChildCommandPolicy};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let environment = BeamEnvironment::from_pairs([
        ("APP_MODE", "test"),
        ("LANG", "C"),
    ])?;
    let vm = Vm::start_blocking(
        VmConfig::new()
            .beam_environment(environment)
            .child_command_policy(ChildCommandPolicy::current_executable()),
    )?;
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

- On Unix, `os:cmd` traps only the calling BEAM process and enforces its
  `max_size` byte bound on output and `exception_on_failure` status frames (set
  a finite `max_size` for untrusted commands).
- `ChildCommandPolicy::current_executable()` creates a private per-VM `PATH`
  directory routing `erl`, Erlang tools, `elixir`, `iex`, and `mix` child
  spawns back to the current executable (extendable via
  `.with_current_executable("...")`, paired with
  `dreamvm::toolchain::dispatch()` under the `toolchain` feature in `main`).
  Each configured VM gets its own private directory without mutating `std::env`.
- `dreamvm::toolchain` (`toolchain` feature, Unix):
  - `dispatch() -> Option<ExitCode>`: dispatches `erl`, `elixir`, `iex`, `mix`,
    and sibling tools or internal helpers when `argv[0]` matches their exact
    name; returns `None` without touching arguments or building a bundle for
    any other program name.
  - `mix(project_dir, build) -> Result<Command, MixError>`: returns a `Command`
    running the current executable as `mix` in `project_dir` with `MIX_ENV`
    from `build.env`, `DREAMVM_CONFIG` cleared, and `MIX_BUILD_PATH` set only
    when `build.build_path` is `Some(...)`.
  - `compile_mix_project(project_dir, build, output) -> Result<(), MixError>`:
    runs `mix compile` via `mix(project_dir, build)`. Callers that need to
    fetch dependencies run `mix(project_dir, build)?.arg("deps.get")` first.

## Lending a Tokio runtime and running multiple local VMs

By default, each `Vm` creates and owns its Tokio runtime. An async host can
lend an existing multi-thread runtime via `VmConfig::tokio_handle`; the lent
runtime must outlive every `Vm` borrowing it, and `Vm::stop` never shuts the
lent runtime down:

```rust
use dreamvm::prelude::*;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start(
        VmConfig::new().tokio_handle(tokio::runtime::Handle::current()),
    )
    .await?;

    let outcome = vm.stop().await?;
    assert_eq!(outcome, ShutdownOutcome::Drained);
    Ok(())
}
```

Multiple `Vm` instances can run concurrently in one OS process with independent
scheduler pools, process tables, registered names, and limits. Keep
`ProcessHandle` for cross-VM safety (`NodeDestError::ForeignProcessHandle`
rejects handles from another `Vm`, and `Node::try_assume_pid_scope` rejects
foreign pids with `PidScopeError::NotLocal`). Co-resident `Vm` instances share
one OS address space and native code image; use `dreamvm::sandbox` for
capability-gated BEAM isolates and separate OS processes when isolating native
code or kernel faults.

## Run as a distributed node

With the `cluster` feature (included in `full`), `NamedVm` registers a node
name with EPMD and accepts Erlang distribution connections, and `VmCluster`
boots an in-process full mesh over a private EPMD:

```rust
use std::time::Duration;
use dreamvm::prelude::*;
use dreamvm::distribution::{VmCluster, VmClusterConfig};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let alpha = NodeName::parse("alpha@127.0.0.1")?;
    let beta = NodeName::parse("beta@127.0.0.1")?;
    let cluster = VmCluster::start(
        VmClusterConfig::new("development-cookie")
            .node(alpha.clone(), VmConfig::new())
            .node(beta.clone(), VmConfig::new()),
    )
    .await?;

    let a = cluster.member(&alpha).expect("declared member");
    assert!(a.connected_nodes().contains(&beta));
    let node: Atom = a
        .node()
        .eval("erlang", "node", (), Duration::from_secs(5))
        .await?;
    assert_eq!(node.as_str(), "alpha@127.0.0.1");

    for (_name, outcome) in cluster.stop().await {
        assert_eq!(outcome?, ShutdownOutcome::Drained);
    }
    Ok(())
}
```

To test how an application behaves when peers stop answering,
`cluster.partition(&[a], &[b, c])` makes each member drop, on receipt, the
application messages that arrive from the other side, in both directions.
`cluster.heal()` restores delivery; dropped messages are not replayed, and a
message already on the wire may arrive after the heal. This is not a full
network split: the connections stay up, so no `nodedown` or `noconnection`
`DOWN` fires, and link, monitor, and exit signals still cross. `partition`
returns `VmClusterError::UnknownMember` for a name that is not a member,
`OverlappingSides` for a member on both sides, and `HubTierPartition` for a
`hub_tier` cluster, whose workers reach each other through core members.

Single-node configuration uses `NamedNodeConfig`:

```rust,no_run
use dreamvm::prelude::*;
use dreamvm::distribution::{EpmdStrategy, NamedNodeConfig, NamedVm};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = NamedVm::start_blocking(
        VmConfig::new(),
        NamedNodeConfig::new(NodeName::parse("app@127.0.0.1")?, "secret-cookie")
            .epmd(EpmdStrategy::Auto, std::net::SocketAddr::from(([127, 0, 0, 1], 4369))),
    )?;
    println!("{} listening on {}", vm.name(), vm.listen_addr());
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

- `EpmdStrategy`: `Auto` (reuse running EPMD or host one), `Embedded` (always
  host), or `External` (require existing EPMD). Dotted/IP hosts use long names
  (`-name`); bare hosts use short names (`-sname`).
- `NamedNodeConfig` configures `hidden(true)`, `net_ticktime`, `peer_cookie`,
  TLS distribution via `NodeTlsConfig` and `TlsVerifyMode`
  (`TlsVerifyMode::MutualAuth`, `TlsVerifyMode::ServerAuth` under `tls`), and
  multi-stream QUIC via `NodeQuicConfig` (`quic`).
- Startup failures return `NamedNodeError` wrapping `BootError`,
  `EpmdStartError`, `DistNodeError` from configuration, listener, or
  registration setup (setting both `tls` and `quic` is rejected, because
  QUIC carries its own TLS settings), or the `SpawnError` of the
  `dreamvm_cluster:members/0` service. `VmCluster::start` returns
  `VmClusterError::Member` for a member that did not start, `Connect` for a
  failed dial (its source is the underlying dial error, such as a refused
  socket connect or a handshake failure), and
  `Mesh` or `Membership` when the members do not converge within the mesh
  deadline, which starts after every dial has connected.
- `NamedNodeConfig`'s `Debug` output redacts the cookie and per-peer cookies.
- `NamedVm::stop` and `VmCluster::stop` close listeners, disconnect peers, and
  unregister EPMD names before draining the VM.

## Resource ceilings, slice budgets, arguments, and OS signals

### Thread, slice, process, and atom controls

- **`VmConfig::thread_ceiling(n)`:** caps concurrent `ProcessSpec::thread`
  processes (`SpawnError::ThreadPoolSaturated { ceiling }` immediately when
  explicitly set; defaults to 16 permits with a 200 ms slot wait).
- **Slice preemption (`SlicePolicy`):** defaults to `4,000` reductions per turn
  (`DEFAULT_SLICE_REDUCTIONS`). Configure with `VmConfig::slice_reductions` or
  `cooperative_scheduling`, and adjust live via `Node::set_slice_reductions` /
  `Node::set_slice_policy`:

```rust
use std::num::NonZeroU32;
use dreamvm::embed::SlicePolicy;
use dreamvm::prelude::*;

let vm = Vm::start_blocking(
    VmConfig::new().slice_reductions(NonZeroU32::new(500).unwrap()),
)?;
let node = vm.node().clone();
assert_eq!(node.slice_reductions(), NonZeroU32::new(500));

node.set_slice_reductions(NonZeroU32::new(1_000).unwrap())?;
node.set_slice_policy(SlicePolicy::Cooperative)?;
assert_eq!(node.slice_budget_handle().load_turn_budget(), u32::MAX);

assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
# Ok::<(), Box<dyn std::error::Error>>(())
```

- **`VmConfig::process_limit(ProcessLimit::new(n)?)`:** VM-wide live process
  ceiling across `1_024..=134_217_727` (rounded up to a power of two, default
  `1_048_576`, matching `erl +P`). Returns `SpawnError::ProcessLimitReached` to
  Rust and raises `error:system_limit` in BEAM.
- `VmConfig::atom_limit(AtomLimit::new(n)?)` caps the VM's atom table at
  exactly `n` atoms. The accepted range is `8_192..=2_147_483_647` and the
  default is `1_048_576`. Interning a new atom when the table is full raises
  `error:system_limit` in BEAM or returns `AtomInternError::TableFull` in Rust.
- **`VmConfig::argument(flag, values)` / `plain_arguments(args)`:** populate
  `init:get_argument/1` and `init:get_plain_arguments/0` (`init:stop/0,1` and
  `halt/0,1` stop the VM with `ShutdownOutcome::Halted { status }`):

```rust
use dreamvm::prelude::*;

let vm = Vm::start_blocking(
    VmConfig::new()
        .argument(atom("sname"), ["alpha"])
        .plain_arguments(["--verbose"]),
)?;
# assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
# Ok::<(), Box<dyn std::error::Error>>(())
```

### OS signals (`VmConfig::os_signals(true)`)

At most one `Vm` per OS process may claim process-wide OS signal handlers
(a second claim fails with `BootError::OsSignals`; stopping the owner releases
the claim). Rust observers attach via `Node::trap_signal` (`SignalTrap`),
`Node::trap_signal_stream` (`SignalStream`), or per-process
`ctx.trap_signal(signal)` (`Delivery::Signal`), and native process bodies exit
via `Ok(())` or `Err(ProcessExit)`:

```rust
use dreamvm::prelude::*;
use dreamvm::process::OsSignal;

let vm = Vm::start_blocking(VmConfig::new().os_signals(true))?;
let trap = vm.node().trap_signal(OsSignal::Term, |_| {
    // Initiate orderly shutdown when SIGTERM arrives.
})?;
# drop(trap);
# assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Share Rust values inside one VM

A VM's extensions are Rust values that its native functions and processes
share, at most one of each type. They suit a connection pool, a cache, or
metrics. Unlike a `static`, they belong to one VM, so several VMs in one program
stay separate:

```rust
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use dreamvm::embed::ExtensionError;
use dreamvm::prelude::*;

#[derive(Default)]
struct Requests(AtomicU64);

let vm = Vm::start_blocking(
    VmConfig::new().with_extension_arc(Arc::new(Requests::default())),
)?;
let node = vm.node().clone();
node.extension::<Requests>()
    .expect("set above")
    .0
    .fetch_add(1, Ordering::Relaxed);

assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
assert!(node.extension::<Requests>().is_none());
assert_eq!(node.insert_extension(1_u8), Err(ExtensionError::VmStopped));
# Ok::<(), Box<dyn std::error::Error>>(())
```

| `Node` method | Behavior |
| --- | --- |
| `extension::<T>()` / `try_extension::<T>()` | Looks up the value. The fallible method distinguishes a missing extension from a stopped VM |
| `insert_extension(value)` / `insert_extension_arc(arc)` | Stores a value, replacing an earlier one of the same type |
| `get_or_insert_extension_with(init)` | Returns the stored value, or stores what `init` returns. Threads that race here can each run `init`, and all get the value stored first |
| `remove_extension::<T>()` | Takes the value out |

Use `with_extension(value)` to register a value under its Rust type or
`with_extension_arc(arc)` to register a shared `Arc<T>` under `T`. Passing
an `Arc<T>` to `with_extension` registers it under `Arc<T>`. The same
methods are available on `IsolateConfig` and `ScriptSandboxBuilder`.
Process and service contexts can read extensions directly. Native functions
read them through the BIF environment.
[Use a value the VM holds](native-functions.md#use-a-value-the-vm-holds)

Use `VmConfig::with_extension_init` when a value needs access to a VM's
previously registered extensions or a pinned `AtomMapSchema`.
Initializers run in configuration order, before application startup and
module loading hooks. If an initializer fails, boot returns
`BootError::ExtensionInit`.

The VM releases its extension references in reverse registration order after
its processes, threads, stop hooks, and resource destructors finish.
Re-registering a type puts the new value last in registration order. External
`Arc` clones keep their values alive until those clones are released.

To sample live and peak memory attributed to a running VM, start it with
`VmConfig::track_memory(true)` or set a ceiling with `VmConfig::max_memory`.
`Node::memory_snapshot()` returns `Some(snapshot)` when accounting is enabled.
The snapshot covers storage attributed to that VM. Arbitrary host Rust
allocations and process-wide allocator statistics are outside that measurement.

## Explicit shutdown (`Vm::stop` and `ShutdownError`)

`VmConfig::drain_timeout(duration)` sets the cooperative shutdown budget
(default 2 seconds):

```rust
use std::time::Duration;
use dreamvm::prelude::*;

let vm = Vm::start_blocking(
    VmConfig::new().drain_timeout(Duration::from_secs(5)),
)?;
assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
# Ok::<(), Box<dyn std::error::Error>>(())
```

`stop` returns `Err(ShutdownError)` only when the background shutdown task
fails: `HostTaskCancelled` or `HostTaskPanicked` (each carrying the Tokio join
error) with the `tokio` feature, or `JoinFailed` without it.
`ShutdownOutcome::Drained` means the cooperative drain finished within its
budget. At the deadline the VM terminates the remaining processes and reports
`TimedOut`. Stop hooks, resource cleanup, and scheduler and process-thread
joins still run, so a blocked thread process can delay the return from
`stop`. Use a separate OS process when you need an enforceable kill deadline.

## Sandboxed scripts and `VmIsolate`

For synchronous on-thread rule evaluation (`ScriptSandbox`) and multi-process
capability-gated BEAM isolates (`VmIsolate`, `PrevalidatedBootImage`,
`VirtualIoRealm`, and `IsolateBridge`), see
[Script sandbox and isolate reference](sandbox.md).
