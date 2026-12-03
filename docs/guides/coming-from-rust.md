# Coming from Rust

DREAM brings BEAM-style isolated actors, mailboxes, links, monitors, registered
names, supervisors, and durable virtual actors into Rust, and optionally runs
Erlang, Elixir, and Gleam bytecode in the same process.

DREAM complements Tokio rather than replacing Tokio's async I/O ecosystem: keep
ordinary Tokio tasks and channels for short request-scoped concurrency, and use
DREAM actors or grains when long-lived stateful workers need isolated failure
boundaries, clean-state restarts, or the ability to send messages to actors on
another machine with the same API.

For a hands-on first walkthrough, follow
[Your first DREAM service](getting-started.md) and run
[`01-rust-rate-limiter`](../../examples/01-rust-rate-limiter/).

## Rust and BEAM concepts side by side

| Familiar Rust tool | DREAM / BEAM concept | Structural difference |
| --- | --- | --- |
| `tokio::spawn` + `mpsc::channel` | Actor (`TypedGenServer` or `ProcessSpec`) | Stable `Pid` and built-in mailbox (~1.5 KiB idle); panics exit only that actor rather than poisoning shared state |
| `Arc<Mutex<State>>` | Sequential actor state (`&mut self`) | One actor owns and mutates its fields one message at a time without locks |
| Manual retry loop / `JoinSet` | `SupervisorSpec` and `Child` | Restarts failed children from a fresh factory closure under a bounded rate limit (`intensity`) |
| `DashMap<Id, Actor>` + SQL row locks | Virtual actor (`GrainSpec`) | Addressed by `(GrainType, GrainId)`; wakes on first call, journals state and effect receipts, and unloads when idle |
| Crate (`Cargo.toml`) | OTP application (`.app`) | A crate is a compile-time library; an OTP application packages modules, live config, and an optional root supervision tree |

## Ownership handles: `Vm`, `Node`, and `ProcessHandle`

DREAM separates runtime ownership from client handles:

- **`Vm`** (`VmConfig`) uniquely owns one running virtual machine, its scheduler
  threads, and its lifecycle. Calling `vm.stop().await` (or `stop_blocking()`)
  drains supervisors cleanly (`ShutdownOutcome::Drained`); dropping `Vm` tears
  down immediately.
- **`Node`** (`vm.node()`) is a cheap, cloneable handle for spawning, calling,
  and sending messages from any task or thread. Dropping a `Node` does not stop
  the VM.
- **`ProcessHandle`** pairs a `Pid` with the VM that created it so handles from
  two independent in-process `Vm` instances cannot collide. Dropping a
  `ProcessHandle` does not stop the actor; await `handle.wait()` when host code
  wants to monitor its exit reason.

```rust
use dreamvm::prelude::*;
use std::time::Duration;

struct PingServer;
impl TypedGenServer for PingServer {
    type Calls = NoMessage;
    type Cast = NoMessage;
    type Info = NoMessage;
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start_blocking(VmConfig::new())?;
    let node = vm.node();

    // Repeatable factory for supervised services:
    let _reusable = node.spawn_service_blocking(
        ServiceSpec::typed(|| PingServer).registered(atom("ping_srv")),
    )?;

    // Or start a preconstructed value once when supervision is not needed:
    let _one_shot = node.spawn_service_once_blocking(PingServer)?;

    let _ = Duration::from_secs(1);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

Use `atom("fixed_name")` for known constant names in your code. Because BEAM
atoms remain interned for the life of the VM, pass untrusted or dynamic runtime
strings to `node.intern_atom(name)`, which enforces the VM's atom limit and
returns `Result<Atom, AtomInternError>`.

## Async vs. `_blocking` calls

Every host method (`Vm::start`, `spawn_service`, `call`, `cast`, `send`,
`Vm::stop`) has an `async` form for Tokio tasks and a `_blocking` twin for
ordinary OS threads or `tokio::task::spawn_blocking`. Inside `async fn`, always
use the `.await` form (calling `_blocking` on a current-thread Tokio runtime or
a DREAM scheduler thread panics). To lend an existing Tokio runtime to DREAM,
pass `VmConfig::new().tokio_handle(tokio::runtime::Handle::current())`; see
[Embedding DREAM](embedding.md).

## What an OTP application is (when adding BEAM code)

When you move from the pure-Rust `actors` profile to the default `full` profile
(see the [features overview](../features.md) for all four Cargo profiles), CLI
flags like `dreamvm daemon --start my_app`, `[project] start_apps` in
`dreamvm.toml`, and `VmConfig::start_application("my_app")` refer to **OTP
applications**.

Unlike a Rust crate, an OTP application is a runtime unit bundling a module set,
a live key/value configuration environment (`application:get_env/2`), and a
dependency list that determines start order. A start callback (absent on
library applications such as `stdlib`) typically launches a root supervision
tree; it must return `{ok, Pid}`, where `Pid` may be an ordinary process:

| Rust concept | OTP application equivalent |
| --- | --- |
| Crate | Module set compiled into `.beam` files |
| `Cargo.toml` dependencies | `.app` dependency list (`application:start/1` requires mandatory dependencies already running) |
| Binary `main()` | Optional application start callback (omitted on library-only applications) |
| Startup config struct | Live application environment (`sys.config`, `config/*.exs`, `Application.get_env/3`) |
| `SupervisorSpec` in user code | Root supervision tree a runnable application typically starts and stops as one unit |

`ensure_all_started` (what `start_apps` calls) starts an application's
dependencies first; `application:start/1` instead requires mandatory
dependencies running already, and `application:stop(App)` stops only `App`,
not its dependencies.

Note that `VmConfig::new()` starts with an empty BEAM code path even in `full`
builds. Use `VmConfig::from_project()` (driven by `dreamvm.toml`),
`VmConfig::with_otp()`, `VmConfig::with_elixir()`, or an embedded
`RuntimeBundle` when loading BEAM applications; see
[Embedding DREAM](embedding.md) and [Application assembly](assembly.md).

## Where to go next

- **First hands-on service:** [Your first DREAM service](getting-started.md)
  (`01-rust-rate-limiter`)
- **Wire shapes and mailboxes:** [Messages and terms](messages-and-terms.md) and
  [Messaging](messaging.md) (see [Terms and codecs](../reference/rust-sdk/terms-and-codec.md)
  for full type tables)
- **Async, Thread, and Fiber homes:** [Process homes](process-homes.md)
  (`03-rust-process-homes`)
- **Panics, exits, cancellation, and supervision:**
  [Errors and process lifecycle](errors-and-lifecycle.md),
  [Supervision](supervision.md) (`02-rust-supervised-workers`), and
  [Lifecycle reference](../reference/rust-sdk/lifecycle.md)
- **Durable virtual actors & clusters:**
  [Durable virtual actors](durable-grains.md) (`04-rust-durable-grains`) and
  [Distributed clusters](distributed-clusters.md)
  (`11-distributed-cluster-and-grains`)
- **Interop & standalone crates:**
  [Call BEAM code from Rust](calling-beam-from-rust.md),
  [Call Rust from BEAM code](calling-rust-from-beam.md),
  [Test from Rust](testing-from-rust.md), and
  [Standalone `erly-*` crates](standalone-erly-crates.md)
  (`14-standalone-erly-inspector`)
