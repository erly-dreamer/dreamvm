# Embedding DREAM in a Rust application

Most descriptions of BEAM interoperability assume the BEAM is in charge and
your code is a guest. Embedding inverts that: your Rust binary owns `main()`,
its CLI, its configuration, and its Tokio runtime, and DREAM runs inside it as
a library.

Use this when you have a Rust application that wants supervised processes,
crash isolation, or access to the Erlang and Elixir ecosystems while keeping
your Rust binary as the outer host.

See [the rate limiter example](../../examples/01-rust-rate-limiter/README.md)
for a pure-Rust Tokio host and
[Rust and Elixir services](../../examples/06-rust-and-elixir-services/README.md)
for a Rust host embedding a Mix project.

## Add `dreamvm` to `Cargo.toml`

`dreamvm` offers four composable profiles (`actors`, `actors + cluster`,
`beam-core`, and default `full`); see the [project README](../../README.md) and
[DREAM features](../features.md) for the full profile comparison. Until DREAM's
crates are published to crates.io, depend on your checkout by path:

```toml
# Pure-Rust local actors and supervision
[dependencies]
dreamvm = { path = "../dreamvm/crates/dreamvm", default-features = false, features = ["actors"] }
```

The Tokio example below also needs a direct dependency:

```toml
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

Leave default features enabled when your host runs Erlang, Elixir, or Gleam
modules alongside Rust services.

## Lend your Tokio runtime

If your application already runs Tokio, pass the current runtime handle so
DREAM schedules async processes on your existing executor:

```rust
use std::time::Duration;
use dreamvm::prelude::*;

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let vm = Vm::start(
        VmConfig::new().tokio_handle(tokio::runtime::Handle::current()),
    )
    .await?;
    // ...
#   let _ = Duration::ZERO;
#   assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
#   Ok(())
}
```

Borrowing means your application keeps ownership: stopping the VM drains DREAM
processes without stopping your Tokio runtime. Omit `tokio_handle` when the
host is synchronous and you want DREAM to build and own its own runtime.

## Give the VM BEAM code

In a full-BEAM build, `VmConfig::new()` starts with an empty code path. When
your binary sits inside a project with a `dreamvm.toml` manifest, call
`VmConfig::from_project()` to attach the configured OTP, Elixir, and project
BEAM code paths and `start_apps` automatically:

```rust,no_run
use dreamvm::prelude::*;

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let config = VmConfig::from_project()?
        .tokio_handle(tokio::runtime::Handle::current());
    let vm = Vm::start(config).await?;
    assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
    Ok(())
}
```

Outside a `dreamvm.toml` project, use `VmConfig::with_otp()` or
`VmConfig::with_elixir()` to discover installed libraries automatically
(honoring `DREAMVM_OTP_ROOT` and `DREAMVM_ELIXIR_ROOT` overrides when set). For
self-contained binaries that ship their own stdlib, use
`VmConfig::with_embedded_otp()`, `VmConfig::with_embedded_elixir()`, or a
`RuntimeBundle` (see the [embedding reference](../reference/rust-sdk/embedding.md)).

BEAM code that reads its command line sees arguments configured on `VmConfig`,
matching `erl -mode embedded -extra input.csv`:

```rust
# use dreamvm::prelude::*;
let config = VmConfig::new()
    .argument(atom("mode"), ["embedded"])
    .plain_arguments(["input.csv"]);
# let _ = config;
```

`init:get_argument(mode)` returns `{ok, [["embedded"]]}` and
`init:get_plain_arguments()` returns `["input.csv"]`. Once OTP's code server
starts, `code:get_mode()` reports the loading mode selected at boot. A BEAM
host without the OTP code server reports `interactive`. Pure-Rust actor hosts
skip BEAM code paths altogether.

## Run Mix and the other tools from your binary

A host that runs Elixir code often needs Mix: to build its Mix project, and
because BEAM code starts tools of its own. A Mix alias calls
`System.cmd("mix", ...)`, Mix compiles a rebar3 dependency with `escript`, and
`peer` starts another node through `erl`. DREAM can run each of these from your
executable, so neither you nor your users need Erlang or Elixir installed.

### Call `dispatch()` first

Enable the `toolchain` feature (Unix), plus `embedded-elixir` so the executable
carries its own Erlang/OTP and Elixir:

```toml
[dependencies]
dreamvm = { path = "../dreamvm/crates/dreamvm", features = ["toolchain", "embedded-elixir"] }
```

Call `dreamvm::toolchain::dispatch()` first in `main`. When the process was
started under a tool name (`mix`, `erl`, `elixir`, `iex`, etc.), `dispatch()`
runs that tool and returns its `ExitCode`. Under your application's own name,
it returns `None` without reading the remaining arguments or building a bundle:

```rust,ignore
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use dreamvm::embed::{MixBuild, VmConfig};
use dreamvm::toolchain::{MixOutput, compile_mix_project};

fn main() -> ExitCode {
    if let Some(exit) = dreamvm::toolchain::dispatch() {
        return exit;
    }

    // Setting an explicit `build_path` guarantees `compile_mix_project` and
    // `VmConfig::from_project_dir_with_mix_build` agree on the build directory
    // even when `MIX_BUILD_ROOT` is set in the environment.
    let build = MixBuild {
        env: "dev".to_owned(),
        build_path: Some(PathBuf::from("_build/dev")),
    };
    if let Err(error) = compile_mix_project(Path::new("beam"), &build, MixOutput::Inherit) {
        eprintln!("{error}");
        return ExitCode::FAILURE;
    }
    let _config = VmConfig::from_project_dir_with_mix_build(Path::new("."), &build);
    ExitCode::SUCCESS
}
```

`compile_mix_project` runs `mix compile` only. When `build.build_path` is
`None`, `MIX_BUILD_PATH` is not set so Mix honors `MIX_BUILD_ROOT` and any
project `:build_path` in `mix.exs`. When a project needs dependencies fetched
first, run `dreamvm::toolchain::mix(dir, &build)?.arg("deps.get")` explicitly.

## Async and blocking APIs

Every lifecycle and messaging operation has both an async and a blocking form.
Inside a Tokio task, use the async methods:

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
let svc = vm
    .node()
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

Outside an async context (such as a synchronous `main` or a dedicated OS
thread), use `Vm::start_blocking`, `spawn_service_blocking`, and
`call_blocking`. Avoid calling `_blocking` methods from inside a Tokio worker
or DREAM scheduler thread, where blocking stalls other work on that thread.

## Reuse one BEAM caller

`Node::with_process` runs an async block on your calling task as one real
process so several calls share a single pid, mailbox, and process dictionary
while borrowing local non-`Send` state:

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

When the block returns, the process exits and any resources tied to its
`resource_owner()` run their owner-down cleanup. For one-off calls that do not
need a shared caller identity, use `Node::eval`.

## Sandbox untrusted BEAM workloads

To evaluate tenant formulas or rules synchronously on the calling Rust thread
under fuel, memory, and BIF caps, use
[`ScriptSandbox`](script-sandbox.md) on the `beam-core` profile. When you need
multi-process isolates, a shared `PrevalidatedBootImage`, custom
`VirtualIoRealm` providers, or cross-isolate bridges, use `VmIsolate` as
documented in the [sandbox SDK reference](../reference/rust-sdk/sandbox.md).
Both `ScriptSandbox` and `VmIsolate` enforce capability, fuel, and memory caps
for BEAM bytecode in-process; hostile workloads or native-code isolation still
require a separate OS process or container boundary (see
[Trust and isolation boundaries](../concepts/trust-and-isolation.md)).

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
children in reverse order, then remaining hosted services retire. `Drained`
confirms their state and captures have finished; `TimedOut` reports that
retirement exceeded the shutdown deadline; `Halted { status }` reports that
BEAM code halted the VM, via a direct `halt/1` or orderly `init:stop/1`
(which shuts the kernel down first). See
[Errors and process lifecycle](errors-and-lifecycle.md) for all shutdown
outcomes.

Finish application-level protocol shutdown (such as awaiting `ssl:close/1` for
TLS `close_notify`) while the VM is still running. When `stop` returns, a
borrowed Tokio runtime stays alive so your host binary shuts down on its own
schedule.

## Iterate with `dreamvm dev`

During local development, enable dev reload on `VmConfig` and bind TCP
listeners through `dreamvm::dev::take_or_bind_listener` so `dreamvm dev` can
hot-reload embedded BEAM and leaf crates in process and hand open listening
sockets across host rebuilds:

```rust,no_run
use dreamvm::dev::take_or_bind_listener;
use dreamvm::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let listener = take_or_bind_listener("127.0.0.1:0")?;
    let vm = Vm::start_blocking(VmConfig::from_project()?.enable_dev_reload())?;
    let _ = listener.local_addr()?;
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

See [Interactive development and hot reload](dev-workflow-and-hot-reload.md)
for the complete development workflow.

## What to read next

- [Run untrusted BEAM scripts in `ScriptSandbox`](script-sandbox.md) and
  [`VmIsolate` sandbox reference](../reference/rust-sdk/sandbox.md).
- [Embedding reference](../reference/rust-sdk/embedding.md): `VmConfig`,
  `RuntimeBundle`, `NamedVm`, limits, and OS signal handling.
- [Ownership and lifetime](../concepts/ownership-and-lifetime.md): VM ownership
  and what `stop` versus `drop` commits.
- [Application assembly](assembly.md): packaging a mixed application into one
  executable.
- [Rate limiter example](../../examples/01-rust-rate-limiter/README.md) and
  [Rust and Elixir services example](../../examples/06-rust-and-elixir-services/README.md).
