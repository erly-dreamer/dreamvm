# Embedding DREAM in a Rust application

Most descriptions of BEAM interoperability assume the BEAM is in charge and
your code is a guest. Embedding inverts that: your Rust binary owns `main()`,
its CLI, its configuration, and its Tokio runtime, and DREAM runs inside it as
a library.

Use this when you have a Rust application that wants supervised processes,
crash isolation, or access to the Erlang and Elixir ecosystems, and rewriting
it as a BEAM release is not the trade you want to make.

The runnable version is the [tokio-host example](../../examples/tokio-host/).

## Choose a compilation profile

`dreamvm` provides four composable feature profiles (all `Apache-2.0`):

- **`actors`**: local supervised Rust actors (pids, mailboxes, links, monitors,
  supervision, and Tokio async and OS-thread process homes; add `fiber` for
  coroutine fibers or `grains` for durable virtual actors), compiling with Rust
  alone.
- **`actors` + `cluster`**: multi-node distributed Rust actors over TCP Erlang
  distribution (`dreamvm-cluster` and `erly-dist`), compiling with Rust alone
  over TCP (`tls` and `quic` are opt-in and add a C toolchain).
- **`beam-core`**: synchronous, Tokio-free BEAM interpreter and `ScriptSandbox`
  (synchronous BEAM isolates, `PrevalidatedBootImage`, and pure-Rust `zlib-rs`),
  compiling with Rust alone; pair with `aot` for ahead-of-time `.text`
  execution in locked-down environments.
- **`full`** (default): complete OTP 29 and Elixir execution, Cranelift JIT and
  AOT, fibers, I/O, crypto, mutual TLS distribution, grains, and Rustler NIF
  support (requires Rust plus a C toolchain).

Until DREAM's crates are published to crates.io, point `path` at your DREAM
checkout:

```toml
# Pure-Rust local actors using the dreamvm profile surface
[dependencies]
dreamvm = { path = "../dreamvm/crates/dreamvm", default-features = false, features = ["actors"] }
```

Leave the default features on for the full BEAM build.

## Lend your Tokio runtime

DREAM does not need OS threads of its own if you already run Tokio. Hand it the
current runtime handle and it borrows it:

```rust
use std::time::Duration;
use dreamvm::prelude::*;

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let vm = Vm::start(
        VmConfig::new().tokio_handle(tokio::runtime::Handle::current())
    ).await?;
    // ...
#   let _ = Duration::ZERO;
#   assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
#   Ok(())
}
```

Borrowing means what it says: your application keeps ownership, and stopping
the VM does not stop your runtime. Async DREAM processes become tasks on the
runtime you already have, rather than a second thread pool competing with it.

Omit `tokio_handle` and the VM builds and owns its own runtime, which is the
right choice when the host is not already async.

## Give the VM BEAM code

In a full-BEAM build, `VmConfig::new()` starts with an empty code path: the VM
has no opinion about where your modules live. Point it at the libraries you
need:

```rust
# use dreamvm::prelude::*;
# #[tokio::main]
# async fn main() {
# let otp_root = std::path::PathBuf::from("/opt/otp");
# let elixir_root = std::path::PathBuf::from("/opt/elixir");
let config = VmConfig::new()
    .tokio_handle(tokio::runtime::Handle::current())
    .library_dir(otp_root.join("lib"))
    .library_dir(elixir_root.join("lib"));
# let _ = config;
# }
```

BEAM code that reads its command line sees the arguments you configure, as if
the VM had been started with `erl -mode embedded -extra input.csv`:

```rust
# use dreamvm::prelude::*;
let config = VmConfig::new()
    .argument(atom("mode"), ["embedded"])
    .plain_arguments(["input.csv"]);
# let _ = config;
```

`init:get_argument(mode)` returns `{ok, [["embedded"]]}`; a repeated flag keeps
each occurrence in order. `init:get_plain_arguments()` returns `["input.csv"]`.

Native-only applications skip this entirely.

## Async and blocking APIs

Every operation has both forms. Inside a Tokio task, use the async ones:

```rust
# use std::time::Duration;
# use dreamvm::prelude::*;
# #[derive(Encode, Decode, Request)]
# #[term(tuple)]
# #[reply(i64)]
# struct Multiply { value: i64, by: i64 }
# struct Multiplier;
# impl TypedGenServer for Multiplier {
#     type Calls = Multiply;
#     type Cast = NoMessage;
#     type Info = NoMessage;
# }
# impl HandleCall<Multiply> for Multiplier {
#     fn handle_call(&mut self, r: Multiply, _: &mut ServiceContext<'_>) -> TypedCallReply<i64, Self> {
#         TypedCallReply::Reply(r.value * r.by)
#     }
# }
# #[tokio::main]
# async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
# let vm = Vm::start(VmConfig::new()).await?;
let svc = vm.node()
    .spawn_service(ServiceSpec::typed(|| Multiplier))
    .await?;

let product = svc
    .call(Multiply { value: 6, by: 7 }, Duration::from_secs(1))
    .await?;
# assert_eq!(product, 42);
# assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
# Ok(())
# }
```

Outside async context (a dedicated thread, or a plain synchronous `main`), use
`Vm::start_blocking`, `spawn_service_blocking`, and `call_blocking`. The
`_blocking` variants are not a lesser API; they are the correct one when there
is no executor to yield to. Calling them from inside an async task is the
mistake to avoid, because it stalls that executor thread.

## Reuse one BEAM caller

`Node::with_process` runs an async body on your own task as a real process, so
several calls share one pid, mailbox, and process dictionary, as they would
from one Erlang process. The body may borrow local, non-`Send` state. The
process exits when the body returns, and resources bound to its
`resource_owner()` run their owner-down cleanup then.

```rust
# use std::time::Duration;
# use dreamvm::prelude::*;
# use dreamvm::process::CallError;
# #[derive(Encode, Decode, Request)]
# #[term(tuple)]
# #[reply(i64)]
# struct Add { left: i64, right: i64 }
# async fn total(node: &Node, calculator: &ProcessHandle) -> Result<i64, Box<dyn std::error::Error>> {
let timeout = Duration::from_secs(2);
let total = node
    .with_process(async |ctx| -> Result<i64, CallError> {
        let first = ctx.call(calculator, Add { left: 1, right: 2 }, timeout).await?;
        ctx.call(calculator, Add { left: first, right: 3 }, timeout).await
    })
    .await??;
# Ok(total)
# }
```

The body's `send`, `call`, and `recv_timeout` are awaits on your task, so they
yield your executor rather than block a thread.
`Node::eval` is the isolated alternative: each evaluation runs in its own
short-lived process.

## Snapshot and sandbox BEAM workloads

If your host evaluates stateless untrusted rules, formulas, or transforms
synchronously without Tokio or background scheduler threads, start with the
10-line [`ScriptSandbox`](script-sandbox.md) (`dreamvm::sandbox::ScriptSandbox`)
on the minimal `beam-core` profile.

When you need multi-process isolates, custom `VirtualIoRealm` providers,
cross-isolate bridges, or a shared pre-warmed `PrevalidatedBootImage`,
`dreamvm::sandbox` also exposes `SnapshotVm` (`VmProfile::SandboxedIsolate`),
letting you capture a boot snapshot once and instantiate capability-gated
isolates sharing its immutable bytecode, frozen atoms, and read-only boot heaps
zero-copy:

```rust
use dreamvm::process::raw::EtfTerm;
use dreamvm::sandbox::{
    ExhaustionPolicy, IsolateConfig, IsolateId, IsolateMemoryQuota, IsolateOutcome, SnapshotVm,
    VirtualIoRealm,
};

fn eval_in_sandbox() -> Result<(), Box<dyn std::error::Error>> {
    let mut template = SnapshotVm::new();
    let image = template.capture_snapshot_before_listen()?;

    let cfg = IsolateConfig::new(IsolateId(1))
        .with_memory_quota(IsolateMemoryQuota {
            max_total_bytes: 16 * 1024 * 1024,
            on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
            ..IsolateMemoryQuota::default()
        })
        .with_io_realm(VirtualIoRealm::strict_pure());

    let mut isolate = SnapshotVm::isolate_from_snapshot(&image, cfg)?;
    let outcome = isolate.call_with_fuel(
        "erlang",
        "abs",
        &[EtfTerm::Integer(-42)],
        10_000,
    )?;
    assert!(matches!(outcome, IsolateOutcome::Completed(_)));
    Ok(())
}
# eval_in_sandbox().unwrap();
```

Each isolate gets private inline-cache tables, a bounded dynamic atom delta,
reduction-fuel preemption (`IsolateOutcome::FuelExhausted`), and a default-deny
`VirtualIoRealm` so pure BEAM tenants cannot touch the host filesystem, network,
or subprocesses unless explicitly granted.

## Shutdown

```rust
# use dreamvm::prelude::*;
# #[tokio::main]
# async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
# let vm = Vm::start(VmConfig::new()).await?;
let shutdown = vm.stop().await?;

if shutdown != ShutdownOutcome::Drained {
    return Err("DREAM stopped without a clean drain".into());
}
# Ok(())
# }
```

`stop().await` (or `stop_blocking()`) drains the VM: supervisors stop their
children, then remaining hosted services are cancelled without orderly
terminate callbacks. `Drained` confirms their state and captures have retired.
If retirement cannot finish within the shutdown deadline, the outcome is
`TimedOut`. When BEAM code calls `init:stop/1` or `halt/1`, the VM stops at
once, as OTP halts, and `stop` reports `Halted { status }` with the requested
exit status. See [Errors and process lifecycle](errors-and-lifecycle.md) for
shutdown outcomes.

Finish application-level protocol shutdown while the VM is running. For OTP
TLS, await `ssl:close/1` when the peer needs a `close_notify` alert. Ordinary
owner exit also follows OTP's established-connection close path. VM teardown
releases the transport without promising that graceful exchange; TCP EOF alone
does not establish receipt of a TLS alert.

When `stop` returns, a borrowed Tokio runtime is still running. Your
application continues, or shuts down on its own schedule. That is the whole
point of embedding: DREAM's lifetime is a span inside your program, not the
other way around.

## Iterate with `dreamvm dev`

During local development, pass `.enable_dev_reload()` on `VmConfig` and bind
TCP listeners through `dreamvm::dev::take_or_bind_listener` so
`dreamvm dev` can hot-reload embedded BEAM and leaf crates in process and hand
listening sockets across outer-binary rebuilds without dropping connections:

```no_run
use dreamvm::dev::take_or_bind_listener;
use dreamvm::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let listener = take_or_bind_listener("127.0.0.1:0")?;
    let vm = Vm::start_blocking(VmConfig::new().enable_dev_reload())?;
    let _ = listener.local_addr()?;
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

See [Interactive development and hot reload](dev-workflow-and-hot-reload.md)
for the complete workflow.

## What to read next

- [Run untrusted BEAM scripts in `ScriptSandbox`](script-sandbox.md):
  synchronous, Tokio-free BEAM rule evaluation under `SandboxSurface` and
  memory/fuel quotas.
- [Ownership and lifetime](../concepts/ownership-and-lifetime.md): who owns
  the VM, and what stopping versus dropping commits.
- [Application assembly](assembly.md): packaging a mixed application into one
  executable.
- [Process homes](process-homes.md): which processes land on the borrowed
  runtime.
- [Tokio host example](../../examples/tokio-host/): this guide as a checked
  program.
- [Embedded Elixir example](../../examples/embedded-elixir/): an Elixir
  application inside a Rust host, on owned and borrowed runtimes.
