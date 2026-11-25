# Embed DREAM in a Rust application

Use `Vm` when a Rust application should own a persistent local VM or a
native DREAM process system. `Vm` owns the scheduler lifecycle.
`Vm::node()` returns the cloneable handle used by host threads and tasks to
spawn processes, send messages, make calls, and, in a BEAM-capable build,
evaluate modules.

## Choose the runtime capability

The default SDK includes the BEAM engine:

```toml
[dependencies]
dreamvm = { path = "../dreamvm/crates/dreamvm" }
```

For a Rust-only application, keep the process model without linking the BEAM
engine:

```toml
[dependencies]
dreamvm = {
  path = "../dreamvm/crates/dreamvm",
  default-features = false,
  features = ["actors"]
}
```

Both modes expose `Vm`, `VmConfig`, `Node`, native process homes,
supervision, process introspection, and bounded shutdown. The default `full`
feature additionally exposes code loading and evaluation, runtime bundles,
the BEAM environment, imports, BIF authoring, and BEAM-facing native child
registration.

DREAM's crates are not published to crates.io yet, so current applications use
source or path dependencies.

## Start and stop

```rust
use std::time::Duration;
use dreamvm::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start_blocking(VmConfig::new())?;
    let node = vm.node().clone();

    // Spawn native processes or make calls through `node`.
    drop(node);

    match vm.stop_blocking() {
        ShutdownOutcome::Drained => Ok(()),
        outcome => Err(std::io::Error::other(format!(
            "DREAM stopped without a clean drain: {outcome:?}"
        ))
        .into()),
    }
}
```

With the `actors` profile, `VmConfig::new()` starts the Rust process kernel.
With the `beam-core` or default `full` profile, it starts a local VM with an
empty code path and a minimal empty runtime bundle. A bare configuration does
not discover a host OTP installation, start distribution or EPMD, install
signal handlers, or start an OTP application controller.

A BEAM-capable VM starts a small `init` process before any user code, so OTP
library code that asks `init` for arguments or boot status gets an answer.
`init:stop/0,1` and `halt/0,1` from BEAM code stop the VM at once, and
`Vm::stop` then reports `ShutdownOutcome::Halted { status }`.

`Vm::stop` consumes the VM, performs a bounded drain, and joins its
scheduler thread. When scoping a VM to one async or blocking block, `Vm::run`
and `Vm::run_blocking` run a closure with `Node` and guarantee bounded graceful
`stop` on both `Ok` and early `?` `Err` returns, returning `(Result<T, E>,
ShutdownOutcome)`:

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

See [Shut down explicitly](#shut-down-explicitly) for the
limits of that drain.

All `*_blocking` methods run directly on ordinary OS threads and in
`tokio::task::spawn_blocking`. A direct call from a multi-thread Tokio task
hands its worker off, but prefer the async method so the rest of the task can
continue. A direct call on a current-thread runtime panics. DREAM scheduler
slots and fibers reject blocking calls and use their scheduler-aware methods.

## Borrow a process from the calling task

`Node::with_process` runs an async body on the caller's own task as a real
process. Its send, call, receive, and process-dictionary operations share one
pid and mailbox, the body may borrow non-Send local state, and the process
exits when the body returns. `Node::eval` remains an isolated
operation with a separate caller. See
[Borrow a process from the calling task](process-homes.md#borrow-a-process-from-the-calling-task)
and the
[borrowed-process example](../../guides/calling-beam-from-rust.md#borrow-a-process-for-a-few-calls).

## Inspect startup failures

`BootError` has the same exhaustive-match shape in native-only and
feature-unified builds. `PanicAbort` rejects a binary built with
`panic = "abort"`, because DREAM contains process panics by unwinding.
`Runtime` retains a typed `SchedulerRuntimeError` when scheduler-thread
creation or the node name fails. Unexpected construction panics remain
`BootPanicked` rather than unwinding through the embedding boundary. If Tokio
cannot return the async startup task, `HostTaskCancelled` and
`HostTaskPanicked` preserve its `JoinError` separately.

BEAM-specific failures use one `BootError::Beam` arm. Classify the opaque
`BeamBootError` with `stage()`, then use its typed accessor. The normal
`Error::source` chain retains the wrapper and concrete source too. When the
live boot driver fails, `as_application_boot_source` returns the complete
`BootExecError`, including detached BEAM reason terms:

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
    }
    match error.as_application_boot_source()? {
        BootExecError::ApplyFailed { reason, .. }
        | BootExecError::KernelProcess { reason, .. } => Some(reason),
        _ => None,
    }
}
```

Use the typed driver-crash, wedge, budget, and spawn-loop variants for runtime
diagnostics. Their messages are useful for logs, but application logic does not
need to parse them.

## Add BEAM modules during development

This section requires the default `beam` feature.

`VmConfig::library_dir` accepts an OTP-style library directory. Each one
contains application directories with `ebin` children:

```rust,no_run
use std::time::Duration;
use dreamvm::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The path names a host OTP installation.
    let vm = Vm::start_blocking(
        VmConfig::new().library_dir("/usr/lib/erlang/lib"),
    )?;

    let total: i64 = vm
        .node()
        .eval_blocking(
            "lists",
            "sum",
            &[vec![1_i64, 2, 3]],
            Duration::from_secs(2),
        )?;
    assert_eq!(total, 6);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

This mode depends on the files remaining installed on the host. It is useful
for local development and tests. Use an immutable runtime bundle or
[`dreamvm build`](assembly.md) when the executable must carry its code.

Small Erlang modules can be compiled directly into a running VM. This is handy
for generated rules, test protocols, and other source that does not need
`-include` files or `epp` macros:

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

The timeout covers scanning, parsing, compilation, and loading. The async form
runs on Tokio's blocking pool, so dropping its future does not stop the
pipeline; the module may still be loaded. The returned `Atom` is the module's canonical BEAM identity, ready
to use in an `Mfa`; call `module.as_str()` when ordinary text is more useful.
Source is parsed as Erlang forms, so every form must end with a dot; an
incomplete trailing form is returned as `CompileError::Parse` instead of being
ignored. `CompileError::Compiler` retains OTP's error and warning terms.

On an ordinary OS thread, use `compile_and_load_blocking` with the same explicit
pipeline timeout. In async code, prefer `compile_and_load`; use
`tokio::task::spawn_blocking` when synchronous composition is required. Both
methods run OTP's compiler modules inside DREAM; they do not invoke `erlc` or
start another VM. The [interop testing example](../../../examples/interop-testing)
uses this path for a small module created during a test.

Adding modules to the code path does not start the applications that own them.
Name the applications the VM should boot before `Vm::start` returns:

```rust,no_run
use std::time::Duration;
use dreamvm::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The paths name host OTP and Elixir installations.
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir("/usr/lib/erlang/lib")
            .library_dir("/usr/lib/elixir/lib")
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

Boot starts `kernel` and `stdlib` through OTP's application controller, then
each requested application with `application:ensure_all_started/1`, so
declared dependencies start first. `start_applications([...])` names several
at once; repeating a name keeps its first position. If an application cannot
start, `Vm::start` returns `BootError::Beam` at `BeamBootStage::ApplicationBoot`
whose `as_application_boot_source()` is a `BootExecError` carrying the OTP
reason term. `Vm::stop` shuts those applications down in reverse order, as
`init` does, before stopping the VM.

The checked [embedded Elixir example](../../../examples/embedded-elixir) takes
this filesystem-backed development path through a complete application. It
compiles the same Elixir module twice, calls a typed Rust service from both
generations, and runs with either a DREAM-owned or host-lent Tokio runtime.

## Install immutable runtime contents

`RuntimeBundle` selects the code carried by one BEAM-capable VM:

| Constructor | Contents | Started at boot |
| --- | --- | --- |
| `RuntimeBundle::minimal(applications)` | Application archives without bundled OTP or Elixir | Nothing; load-only |
| `RuntimeBundle::otp(otp, applications)` | OTP plus application archives | `kernel` and `stdlib` |
| `RuntimeBundle::elixir(otp, elixir, applications)` | OTP, Elixir, and application archives | `kernel`, `stdlib`, and `elixir` |

The selection belongs to `VmConfig`; it is not process-global. Cloned
bundles share immutable archive bytes. A minimal bundle only supplies code:

```rust
use dreamvm::prelude::*;
use dreamvm::embed::{ApplicationBundle, RuntimeBundle};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = RuntimeBundle::minimal(ApplicationBundle::empty());
    let vm = Vm::start_blocking(VmConfig::new().runtime_bundle(runtime))?;
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

An application archive enters the bundle through `EmbeddedApplication`, and
`start_application` adds it to the profile's boot list:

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
[embedded rules example](../../../examples/embedded-rules) compiles with `erlc`,
embeds the resulting archive with `include_bytes!`, and proves that only the
copied executable is needed at runtime.

`Vm::start` boots the profile's applications through OTP's application
controller before it returns, as `erl` does for its boot script, then each
application `start_application` names, with `application:ensure_all_started/1`.
Other bundled application archives stay loadable but stopped. This keeps
library-only dependencies available without assuming that every bundled
application should run.

## Configure the BEAM environment

This section requires the default `beam` feature.

The default BEAM environment is a one-time snapshot taken when `Vm::start`
runs. Select an empty environment or a complete replacement when the VM should
not inherit the host environment:

```rust
use dreamvm::prelude::*;
use dreamvm::embed::{BeamEnvironment, BeamEnvironmentError};

let environment = BeamEnvironment::from_pairs([
    ("APP_MODE", "test"),
    ("LANG", "C"),
])?;
let config = VmConfig::new().beam_environment(environment);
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

On Unix, `os:cmd` traps only its calling BEAM process while the shell runs, so
other processes on that scheduler continue. Its `max_size` option bounds the
pipe read, and a background process that inherits the output pipe does not
delay return after the command's EOT marker. With `exception_on_failure`, that
same bound also governs the framed exit status and can raise `badarg` when it
cannot contain the frame. The decoded status retains Erlang's arbitrary integer
range. A finite bound limits output and status buffering independently;
`max_size => infinity` deliberately leaves both without a byte ceiling, so use
a finite value for untrusted commands. Killing the caller closes the reader but
leaves the shell to finish naturally, as it does for an OTP port.

On Unix, the environment preserves native strings byte-for-byte, including
values that are not valid UTF-8.

## Let BEAM code start bundled tools

Mix aliases and tasks usually stay inside their current VM. Some tasks and
dependencies start another `mix`, `elixir`, `erl`, or build tool process. A
self-contained application should route DREAM's language tools back through
its own executable instead of depending on the host `PATH`.

Give the VM a `ChildCommandPolicy` that routes those names back to the current
executable:

```rust
use dreamvm::prelude::*;
use dreamvm::embed::{BeamEnvironment, ChildCommandPolicy};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start_blocking(
        VmConfig::new()
            .beam_environment(BeamEnvironment::empty())
            .child_command_policy(ChildCommandPolicy::current_executable()),
    )?;
    // System.cmd("mix", ...) inside this VM now starts this executable.
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

The executable must then act as the tool when it is started under that name.
Add `dreamvm-cli` beside the SDK and, before parsing the application's own
arguments, call `dreamvm_cli::dispatch_compat_tool_with_bundle(&bundle)` with
the runtime bundle from `dreamvm_cli::compiled_runtime_bundle`. It returns
`Some(exit_code)` when argument zero names a bundled launcher, and `None`
otherwise.

`ChildCommandPolicy::current_executable()` selects DREAM's `erl`, Erlang tool,
Elixir, IEx, and Mix basenames. Add an application-owned name with
`with_current_executable("rebar3")` or a similar basename, then handle that
argv-zero name in the application's `main`. DREAM cannot infer the behavior of
an application-specific command.

The policy changes only the selected VM's environment. It creates a private
command directory for that `Vm`, prepends it to the VM's `PATH`, and creates
a private writable `HOME` only when the configured environment has none. It
does not mutate Rust's process environment, and two local VMs receive distinct
directories. An empty policy is a no-op.

This handles child-process re-entry, including `System.cmd("mix", ...)` from a
Mix alias. It does not package arbitrary external programs. A task that calls
`git`, `make`, a native compiler, or a shell still needs that executable in the
VM environment or a separate application policy.

## Lend DREAM a Tokio runtime

By default, each `Vm` creates and owns a Tokio runtime for async native
processes and VM work. An async host can lend its current runtime with
`VmConfig::tokio_handle`. The host needs its own Tokio dependency because
`dreamvm` does not re-export Tokio.

Start, spawn, and stop operations have async forms for Tokio applications:

```rust
use dreamvm::prelude::*;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start(
        VmConfig::new().tokio_handle(tokio::runtime::Handle::current()),
    )
    .await?;

    let node = vm.node().clone();
    // Async Node spawn, call, and send operations can be awaited directly.
    drop(node);

    let outcome = vm.stop().await?;
    assert_eq!(outcome, ShutdownOutcome::Drained);
    Ok(())
}
```

The lent runtime must outlive every VM using it. DREAM never shuts it down.
Multiple VMs may borrow the same handle; stopping one leaves the runtime and
the other VMs running.

A scheduler waiting for a BEAM timer still wakes for new host calls, async
completions, and trace control work. Those requests do not wait for that
unrelated timer to expire.

The checked [Tokio-host example](../../../examples/tokio-host) adds a typed
service and awaited call to this lifecycle against a native-only VM. The
[embedded Elixir example](../../../examples/embedded-elixir) checks the same
ownership choice while the VM boots Elixir and reloads live code.

## Run multiple local VMs

Multiple `Vm` instances can run concurrently in one process. Each has its
own scheduler threads, process table, registered names, limits, shutdown
state, and, in a BEAM-capable build, code path and BEAM environment.

Local pid values can collide between these VMs. Keep the `ProcessHandle`
returned by a spawn and use it for calls and sends. The handle remembers its
VM, so another VM's `Node` rejects it with
`NodeDestError::ForeignProcessHandle` instead of delivering to a colliding
pid. `handle.pid()` is the BEAM pid for protocols and diagnostics.
`node.try_assume_pid_scope(&pid)?` turns a pid back into a handle on that
node. It does not check liveness; a pid of another node or of an earlier
incarnation returns `PidScopeError::NotLocal`.

A plain `Vm` is not distributed: it does not connect to other VMs, and a
send to another node's name or pid returns `NodeDestError::RemoteUnsupported`
or `NodeDestError::RemotePidUnsupported`. Run it as a named node, below, to
join a cluster. VMs in one process still share one address
space, allocator, native code image, and process-wide host facilities, so use
separate OS processes or containers when crash, memory, or hostile-tenant
isolation matters.

## Run as a distributed node

This section requires the default `beam` feature.

`NamedVm` boots a VM under a node name, registers that name with EPMD, and
accepts connections, so Erlang and Elixir nodes and other DREAM VMs can link,
monitor, call, and send to its processes. `VmCluster` starts several named VMs
in one process as a full mesh over a private EPMD, which suits development and
tests:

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
        .eval("erlang", "node", Vec::<i64>::new(), Duration::from_secs(5))
        .await?;
    assert_eq!(node.as_str(), "alpha@127.0.0.1");

    for (_name, outcome) in cluster.stop().await {
        assert_eq!(outcome?, ShutdownOutcome::Drained);
    }
    Ok(())
}
```

`VmCluster::start` returns once every member has connected to every other.
The cluster's EPMD runs on the Tokio runtime that started it, for the
cluster's life.

A single node uses `NamedVm` with a `NamedNodeConfig`:

```rust,no_run
use dreamvm::prelude::*;
use dreamvm::distribution::{EpmdStrategy, NamedNodeConfig, NamedVm};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Joins the EPMD other nodes on this host use.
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

`EpmdStrategy::Auto` uses an EPMD already answering at the address and hosts
one when none does; `Embedded` always hosts one and `External` only borrows.
The node takes the incarnation number EPMD assigns. A name whose host part is
dotted or an address is a long name (`-name`); otherwise it is short
(`-sname`). `hidden(true)`, `net_ticktime`, `tls`, and `peer_cookie` match
`erl -hidden`, `-kernel net_ticktime`, TLS distribution, and
`erlang:set_cookie/2`. A start failure is a `NamedNodeError`: the VM's
`BootError`, an `EpmdStartError`, or a `CoreNodeError` from the listener or
the registration.

`NamedVm::stop` ends distribution, closing the listener and peer connections
and releasing the name, before the VM drains. BEAM code on a named VM sees
`node()`, `nodes()`, and remote pids as on an `erl -name` node.

## Bound blocking process homes

`VmConfig::thread_ceiling(n)` limits concurrent `ProcessSpec::thread`
processes. A spawn beyond the limit returns
`SpawnError::ThreadPoolSaturated { ceiling }` at once; it is not queued.
Without `thread_ceiling`, a `Vm` admits 16 thread processes and a spawn waits
up to 200 ms for a slot before failing the same way.

The limit does not apply to Tokio tasks, scheduler fibers, or Tokio's own
blocking pool.

## Tune scheduler slice preemption

By default, every scheduler turn gives a BEAM process 4 000 reductions before
preempting it. `VmConfig::slice_reductions` sets an initial positive budget,
`VmConfig::cooperative_scheduling` disables reduction preemption for pure
cooperative turns (`u32::MAX` turn budget), and `Node::set_slice_reductions` or
`Node::set_slice_policy` updates the running VM without restarting:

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

## Bound the VM process count

`VmConfig::process_limit` applies one live-process ceiling across the whole VM:

```rust
use dreamvm::prelude::*;

let vm = Vm::start_blocking(
    VmConfig::new().process_limit(ProcessLimit::new(100_000)?),
)?;
# assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
# Ok::<(), Box<dyn std::error::Error>>(())
```

The count includes BEAM processes, native async/thread/fiber homes, and
runtime-owned helpers on every scheduler worker. A Rust start beyond the limit
returns `SpawnError::ProcessLimitReached`; a BEAM spawn raises
`error:system_limit`. Scheduler placement does not change the count. Current
residents stay on their admission worker, and any later owner-granted movement
must retain the same admission. Each `Vm` owns an independent limit, so one
embedded VM cannot consume another's allowance.

The default matches OTP's `1_048_576` process ceiling. `ProcessLimit::new`
accepts the same `1_024..=134_217_727` range as `erl +P` and, like `erl`,
rounds the value up to a power of two: `ProcessLimit::new(100_000)` admits
131 072 processes, and `erlang:system_info(process_limit)` reports 131 072.

## Bound the VM atom count

`VmConfig::atom_limit` selects the table capacity before the VM loads code:

```rust
use dreamvm::prelude::*;

let vm = Vm::start_blocking(
    VmConfig::new().atom_limit(AtomLimit::new(262_144)?),
)?;
# assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
# Ok::<(), Box<dyn std::error::Error>>(())
```

The checked range is `8_192..=2_147_483_647`, the same as `erl +t`, and the
default is `1_048_576`. As in OTP, the table holds the value rounded up to a
multiple of 1 024. BEAM modules, dynamically created BEAM atoms, and
`Node::intern_atom` consume the same allowance across every scheduler worker.
When the table is full, a BEAM call that would create an atom raises
`error:system_limit` and loading a module that needs one fails; the VM keeps
running, where OTP would stop the emulator. Each `Vm` has its own
admission count. Co-resident VMs still share DREAM's process-wide packed atom
identity registry, so an atom limit is a resilience bound rather than a
security boundary.

## Give BEAM code command-line arguments

An embedded VM does not boot OTP's own `init`, so it starts a small `init`
that answers OTP's init requests from `VmConfig`. Library code that reads
arguments or waits for startup, such as the compiler and the scanner, then
works as on a node started by `erl`:

```rust
use dreamvm::prelude::*;

let vm = Vm::start_blocking(
    VmConfig::new()
        .argument(atom("sname"), ["alpha"])
        .plain_arguments(["--verbose"]),
)?;
// init:get_argument(sname) -> {ok, [["alpha"]]}
// init:get_plain_arguments() -> ["--verbose"]
# assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
# Ok::<(), Box<dyn std::error::Error>>(())
```

`argument` adds one `-flag value...` occurrence; repeated flags keep their
order, as `erl` does. `plain_arguments` sets what follows `-extra`; it
defaults to empty. As `erl` does, the VM puts `root`, `bindir`, and
`progname` first when OTP is on the code path (OTP's code server reads
`root`), then `home` when `HOME` is set. With no terminal it then selects
`-user dreamvm_user_io`, DREAM's I/O server, which writes to standard output;
configure `user` or `nouser` yourself to choose otherwise. No boot script runs, so `init:get_status()` reports
`{started, started}` from the start. `init:stop/0,1`, `reboot/0`, and
`restart/0,1` stop the VM at once with the halt status; `Vm::stop` then
returns `ShutdownOutcome::Halted { status }`. There is no in-place restart.

## Own the process's OS signals

Signal handlers belong to the whole OS process, so at most one VM in it owns
them. `VmConfig::os_signals(true)` makes this VM the owner, as the `erl`
emulator owns its signals: `os:set_signal/2` then takes effect, and a signal set
to `handle` reaches `erl_signal_server` as `{notify, Signal}`. A second owning
VM fails to start with `BootError::OsSignals`; stopping the owner restores each
signal's default action and frees the claim. Without it, `os:set_signal/2`
changes nothing.

Rust code can trap a signal on an owning VM:

```rust
use dreamvm::prelude::*;
use dreamvm::process::OsSignal;

let vm = Vm::start_blocking(VmConfig::new().os_signals(true))?;
let trap = vm.node().trap_signal(OsSignal::Term, |_| {
    // Begin an orderly shutdown instead of SIGTERM's default action.
})?;
# drop(trap);
# assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
# Ok::<(), Box<dyn std::error::Error>>(())
```

A trapped signal never takes its default action, so the observer acts in its
place; it runs on the signal dispatcher thread and must return promptly.
Dropping the returned `SignalTrap` removes the trap. `trap_signal_stream`
offers the same as a stream. An async, thread, or fiber process can call
`trap_signal(signal)` on its context to receive each occurrence as
`Delivery::Signal` until the process exits.

## Shut down explicitly

`Vm::stop` and `Vm::stop_blocking` stop supervision trees started from Rust,
wait for bounded scheduler work, and join the scheduler threads. Remaining
hosted services are cancelled without orderly terminate callbacks. Both
methods return an outcome that must be inspected; a joined scheduler does not
necessarily mean every process drained cleanly.

The default cooperative deadline is two seconds. Choose another drain budget
with `VmConfig::drain_timeout`:

```rust
use std::time::Duration;
use dreamvm::prelude::*;

let vm = Vm::start_blocking(
    VmConfig::new().drain_timeout(Duration::from_secs(5)),
)?;
let outcome = vm.stop_blocking();
assert_eq!(outcome, ShutdownOutcome::Drained);
# Ok::<(), Box<dyn std::error::Error>>(())
```

`ShutdownOutcome::Drained` means bounded scheduler work and hosted state and
capture retirement completed. `TimedOut` means the deadline elapsed; a blocked
Rust destructor may still be running on an owned or borrowed executor. Async shutdown returns
`Result<ShutdownOutcome, ShutdownError>` so a cancelled or panicked Tokio
blocking task remains distinct from the scheduler's own outcome. Both error
variants retain the original task failure without requiring the application to
name Tokio's error type:

```rust
use dreamvm::embed::ShutdownError;

fn shutdown_task_source(
    error: &ShutdownError,
) -> &(dyn std::error::Error + 'static) {
    match error {
        ShutdownError::HostTaskCancelled { source }
        | ShutdownError::HostTaskPanicked { source } => source,
    }
}
```

The deadline bounds cooperative scheduler work; it is not preemption. A Rust
fiber, BIF, or runtime-service callback which blocks the scheduler thread can
also prevent it from observing the deadline. `stop` still waits for the
scheduler thread to join. Use a separate OS process when shutdown itself needs
a hard wall-clock bound against untrusted or potentially wedged code.

Dropping `Vm` stops it without waiting for the drain. The final binary must use `panic = "unwind"`;
`Vm::start` returns `BootError::PanicAbort` for an aborting panic strategy.

## Pre-warmed snapshots and capability-gated isolates

This section requires the `beam-core` (or default `full`) profile.

For synchronous, stateless rule or script evaluation without Tokio or
background scheduler threads, start with the 10-line
[`ScriptSandbox`](sandbox.md) ([script sandbox guide](../../guides/script-sandbox.md))
on `beam-core` before configuring lower-level `SnapshotVm` isolates.

When an application instantiates many short-lived or multi-tenant BEAM instances
that need multi-process isolates, custom `VirtualIoRealm` providers, or
cross-isolate bridges, `dreamvm::sandbox` provides `PrevalidatedBootImage` and
`SnapshotVm`:

- **Snapshot capture and sub-millisecond restore:** `capture_snapshot_before_listen`
  compacts quiescent actor heaps into read-only old-generation slices, seals boot
  atoms, and freezes module bytecode and literals into a reusable
  `PrevalidatedBootImage`. `SnapshotVm::from_snapshot` and
  `SnapshotVm::isolate_from_snapshot` share those immutable buffers zero-copy
  while advancing local reference IDs and reseeding fresh OS randomness.
- **Capability-gated isolates:** `IsolateConfig` bounds per-isolate heap, binary,
  ETS, process, atom-delta, and mailbox usage (`IsolateMemoryQuota`, raising
  `system_limit` or terminating only the isolate without aborting the host
  process), preempts execution at reduction boundaries (`call_with_fuel`,
  `resume_with_fuel`, and `IsolateSchedulerPool`), and enforces a default-deny
  `VirtualIoRealm` across filesystem (`VfsProvider`), sockets
  (`SocketProvider`), ports (`PortCapability`), clocks (`ClockEntropyProvider`),
  and dynamic code loading (`CodeLoadPolicy`).
- **Explicit cross-isolate bridges and redacted forensics:** `IsolateBridge`
  copies value terms between `IsolateEndpoint` handles under a byte ceiling
  while recording CBOR events to an `AuditSink`, and `capture_crashdump` omits
  sibling isolates and redacts processes with `process_flag(sensitive, true)`.

```rust
use std::sync::Arc;
use dreamvm::process::raw::EtfTerm;
use dreamvm::sandbox::{
    AuditSink, CborVecAuditSink, ExhaustionPolicy, IsolateBridge, IsolateConfig, IsolateId,
    IsolateMemoryQuota, IsolateOutcome, SnapshotVm, VirtualIoRealm,
};

let mut base = SnapshotVm::new();
let image = base.capture_snapshot_before_listen()?;

let audit: Arc<dyn AuditSink> = CborVecAuditSink::new();
let cfg = IsolateConfig::new(IsolateId(1))
    .with_memory_quota(IsolateMemoryQuota {
        max_total_bytes: 16 * 1024 * 1024,
        on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
        ..IsolateMemoryQuota::default()
    })
    .with_io_realm(VirtualIoRealm::strict_pure())
    .with_audit_sink(Arc::clone(&audit));

let mut isolate = SnapshotVm::isolate_from_snapshot(&image, cfg)?;
let outcome = isolate.call_with_fuel(
    "erlang",
    "abs",
    &[EtfTerm::Integer(-42)],
    10_000,
)?;
assert!(matches!(outcome, IsolateOutcome::Completed(_)));

let (ep_a, _ep_b) = IsolateBridge::pair(IsolateId(1), IsolateId(2), 4096, Some(audit));
ep_a.send(&EtfTerm::SmallInteger(7))?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

When matching `EtfTerm` (`erly_etf::Term`) results returned from
`call_with_fuel` or `IsolateBridge`, note that `Term::SmallInteger(u8)`,
`Term::Integer(i32)`, and `Term::BigInt(BigInt)` reflect the ETF wire tag
(`SMALL_INTEGER_EXT`, `INTEGER_EXT`, and `SMALL_BIG_EXT`/`LARGE_BIG_EXT`),
whose decoded numeric ranges can overlap when external encoders emit
non-minimal tags (for example, `1` encoded as `SMALL_BIG_EXT` decodes as
`Term::BigInt`). Prefer `erly_etf::term_to_i64` or `erly_etf::term_to_u64`
instead of matching a single integer variant.

## Current limits

- A plain `Vm` is not distributed; run it as a `NamedVm` to join other nodes.
  On a named VM, Rust sends reach processes on other nodes, but Rust calls
  reach only processes on this node.
- A filesystem code path or minimal bundle starts no OTP application unless
  `start_application` names one.
- Embedded application startup runs ordered `ensure_all_started` requests, not
  arbitrary release boot scripts.
- Plain `Vm` instances in one process are not security sandboxes or independent
  crash domains; use `dreamvm::sandbox` for in-process memory, fuel, and
  I/O capability isolation of pure BEAM workloads, and combine it with OS
  process or container boundaries when isolating native code or kernel faults.
- Graceful shutdown does not promise termination callbacks for arbitrary
  detached work.
- Embedded idle memory, executable-size, and CPU costs do not yet have
  maintained release measurements.

See [Known limitations](../known-limitations.md) for the broader runtime list
and [Process homes](process-homes.md) for the native execution choices.
