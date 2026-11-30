# Troubleshooting

This guide covers common issues when building DREAM from source, compiling
against the Rust SDK, configuring `dreamvm.toml`, and starting a node. For
triage on a live production node, see the symptom-indexed
[diagnostic runbook](../reference/operations/diagnostics.md).

## Building DREAM

### Cargo cannot find `dreamvm` or `erly-*` crates

DREAM is pre-1.0 (`0.1.0-dev`) and not published to crates.io yet. Both `erly-*`
and `dreamvm-*` crates live under `crates/` in the DREAM repository. Point
external `Cargo.toml` dependencies at `<dreamvm-checkout>/crates/dreamvm` (or
`crates/erly-*` for standalone foundation crates), or scaffold projects with
`dreamvm new`.

### Toolchain missing or compiler version mismatch

DREAM pins Rust, Erlang/OTP, Elixir, Gleam, `rebar3`, `just`, and
`cargo-nextest` in `mise.toml` and `rust-toolchain.toml`. Install and verify the
active versions:

```console
mise install
mise current
```

If `RUSTUP_TOOLCHAIN` is set in your shell environment, it overrides
`rust-toolchain.toml`; unset it or run Cargo through `mise exec --`.

### Default CLI build asks for Erlang and Elixir

The default `dreamvm-cli` build compiles the Erlang and Elixir standard
libraries into embedded runtime archives at build time so the resulting binary
runs standalone. Pure-Rust applications avoid BEAM build dependencies by setting
`default-features = false, features = ["actors"]` (or `["actors", "cluster"]`)
on `dreamvm` in `Cargo.toml`.

### `just preflight` stops on prerequisites

`just preflight` verifies every pinned release tool and locked Hex/`rebar3`
fixture archive upfront rather than skipping tests. Run `mise install`, or run
`mise exec -- cargo xtask check-preflight-prerequisites` to see which tool or
cache entry is missing.

## Compiling against the Rust SDK

### `#[bif]` fails with missing `__BIF_MODULE`

Every `#[bif]` function needs a target BEAM module name. Either place the
statement form `bif_module!("my_mod");` at the crate root (`src/lib.rs`, where
`#[bif]` resolves `crate::__BIF_MODULE`), wrap declarations in the block form
`bif_module! { module: "my_mod", ... }`, or pass `module = "my_mod"` directly on
functions in nested modules (`#[bif(module = "my_mod", typed)]`).

### `#[bif]` reports an unknown key or rejects `schedule`

`#[bif(...)]` accepts `module`, `name`, `arity`, `typed`, `schedule`,
`capability`, `visibility`, `wants_process`, and `charge_owner` (DREAM uses
automatic adaptive reduction accounting rather than static `cost = ...`
annotations).

`schedule = "dirty_cpu"` and `schedule = "dirty_io"` require `typed`:

- **Typed dirty BIFs (`#[bif(module = "...", typed, schedule = "dirty_cpu")]`):**
  run on the dirty pool using owned argument types (`Bytes`, `String`,
  `Vec<u8>`); borrowed `&str`, `&[u8]`, `&mut BifCtx`, and `&mut BifEnv`
  parameters are rejected at compile time.
- **Untyped `#[bif]` callbacks:** run synchronously on normal scheduler threads
  with `&mut BifCtx` or `&mut BifEnv` and return `BifRet`. They cannot suspend
  mid-call; move blocking or async work to a `typed` dirty BIF, a `ProcessSpec`
  actor, or a `TypedGenServer` service instead.

### A protocol struct fails to encode or decode

Every struct or enum crossing a mailbox needs `#[derive(Encode, Decode)]`, as do
all nested field types. Derived structs and enums reject bare `Vec<u8>` fields
at compile time because `Vec<u8>` has list semantics rather than binary
semantics: use `Bytes` for BEAM binaries, or add `#[term(byte_list)]` when a
list of byte integers is intended.

### `ProcessExit` is not in scope

`ProcessSpec` bodies (`async_task`, `thread`, and `fiber`) return
`Result<(), ProcessExit>`. Import `use dreamvm::prelude::*;` (or
`dreamvm::process::ProcessExit`) to bring `ProcessExit` into scope.

## Configuring `dreamvm.toml` and assembling binaries

### `dreamvm.toml` rejects an unknown field

Every table in `dreamvm.toml` (`[project]`, `[rust]`, `[build]`, `[dev]`,
`[vm]`, `[limits]`, `[node]`, `[logging]`, `[observability]`, `[[test.sim]]`)
rejects unknown keys so typos fail immediately:

- Put Cargo crate dependencies and `dreamvm` profile features in `Cargo.toml`
  rather than `[rust]`; `[rust]` configures `manifest`, `packages`,
  `companion_modules`, and user-crate flags.
- Place runtime selection and BEAM producer settings under `[project]` and Cargo
  settings under `[rust]`. Run `dreamvm config check` and
  `dreamvm config effective` to see the effective value of every setting and
  whether it came from defaults, `dreamvm.toml`, an environment variable, or a
  CLI flag.

```toml
[project]
name = "my_app"
runtime = "elixir"
beam = { kind = "mix" }
start_apps = ["my_app"]

[rust]
manifest = "native/Cargo.toml"
companion_modules = ["Elixir.MyApp.Native"]
```

### Linked Rust crate is not discovered

When `[rust] manifest` is omitted, `dreamvm` checks `native/Cargo.toml`,
`native/service/Cargo.toml`, and root `Cargo.toml`, preloading library crates
that depend on `dreamvm`, `dreamvm-liveview`, or `rustler`. Ensure the crate
defines a `[lib]` target and belongs to the workspace, or set `[rust] manifest`
and `[rust] packages` explicitly in `dreamvm.toml`.

### Reproducible CI builds

Pass `dreamvm build --locked` in CI so Cargo, Mix, `rebar3`, and Gleam enforce
committed lockfiles (`Cargo.lock`, `mix.lock`, `rebar.lock`, `manifest.toml`)
and ignore local `dreamvm.local.toml` overrides.

## Starting a VM and calling across boundaries

### Embedded `Vm::start` has an empty BEAM code path

`VmConfig::new()` starts with an empty code path so pure-Rust actor hosts pay
nothing for BEAM modules they do not use. When your embedded Rust host loads
Erlang, Elixir, or Gleam applications, configure the VM from `dreamvm.toml` or
attach a runtime root or bundle:

```rust,no_run
use dreamvm::prelude::*;

fn build_config() -> Result<VmConfig, Box<dyn std::error::Error>> {
    // Resolves runtime, managed BEAM build paths, and start_apps from dreamvm.toml:
    let config = VmConfig::from_project()?;
    Ok(config)
}
```

Outside a `dreamvm.toml` project, use `VmConfig::with_otp()`,
`VmConfig::with_elixir()`, `VmConfig::with_embedded_otp()`, or
`VmConfig::library_dir(...)`, and add `start_application("...")` for OTP
applications that must start during boot; see [Embedding DREAM](embedding.md).

### `TestVmError::NoOtpRoot` in Rust tests

Toolchain discovery could not locate an Erlang/OTP installation. Run
`mise install` (or execute Cargo through `mise exec --`) so the pinned OTP
toolchain is available.

### `SpawnError::ThreadPoolSaturated`

Active `ProcessSpec::thread` workers reached `VmConfig::thread_ceiling(n)`.
Increase `.thread_ceiling(n)` when the workload genuinely blocks OS threads, or
move non-blocking I/O loops to `ProcessSpec::async_task`; see
[Process homes](process-homes.md).

### `SpawnError::VmStopped` or `AtomInternError::VmStopped`

The owning `Vm` has begun shutting down or was dropped. Keep `Vm` alive for the
lifetime of your application and call `vm.stop().await` (or `stop_blocking()`)
during orderly exit.

### `CallError::Timeout` or `ImportError::Undef`

- **`Timeout`:** check whether the target process died, has a backed-up mailbox
  (`ProcessHandle::summary` or `dreamvm top`), or blocked a shared scheduler
  thread before increasing the `Duration` deadline.
- **`ImportError::Undef`:** verify the module is loaded, the function arity
  matches the Rust parameter count, and Elixir modules include the `"Elixir."`
  prefix (`#[beam_module("Elixir.MyApp.Policy")]`).
- **`ImportError::Unavailable`:** the binary compiled with a pure-Rust profile
  (`actors` or `actors, cluster`); enable `beam-core` or default `full` to run
  BEAM bytecode.

### Messages arrive as `Delivery::Foreign`

The sender's wire shape and the receiver's `Decode` type differ, most commonly
because one side encodes a map (DREAM's default for named structs) while the
other expects a positional tuple (`#[term(tuple)]`).

### Captured Rust `Fun` raises `callback_*`

Closures created with `Node::{fun, fun_async, fun_mut, fun_once}` raise specific
atoms when custody rules are violated: `error:callback_busy` (calling a
`fun_mut` while its body is running, from any process),
`error:callback_poisoned` (`fun_mut` panicked previously),
`error:callback_consumed` (calling `fun_once` twice), `error:callback_closed`
(closed via `FunControl::close()` or escaped `with_callback_scope`), and
`error:callback_unavailable` (sent to a remote node).

### `dreamvm_sim` / `DreamVM.Sim` returns `{error, not_in_simulation}`

Fault-injection and virtual-time functions on `:dreamvm_sim` and `DreamVM.Sim`
are active only under `dreamvm test --sim`, `SimVm`, or `SimCluster`; normal
nodes return `false` from `dreamvm_sim:is_active/0` (`DreamVM.Sim.active?/0`).

### Duplicate `-setcookie` flags fail distribution handshake

Matching OTP's `auth:init_setcookie/3`, passing `-setcookie` more than once
(for instance in both `ERL_FLAGS` and CLI flags) causes the duplicate flags to
be ignored and falls back to `$HOME/.erlang.cookie`. Configure the cluster
cookie from a single source (`[node] cookie` in `dreamvm.toml`, `DREAMVM_COOKIE`,
or `--cookie`).

## Running a node and checking OTP parity

Validate configuration and host health before starting a daemon:

```console
dreamvm doctor
dreamvm config check
dreamvm daemon --config dreamvm.toml --check
```

If observable behavior on a `.beam` module differs from the `mise.toml`-pinned
OTP release and is not listed as an additive extension, check
[OTP parity gaps](../reference/otp-parity-gaps.md) and the
[BEAM compatibility matrix](../reference/beam-compat-matrix.md).

## What to read next

- [Diagnostic runbook](../reference/operations/diagnostics.md): live production
  node triage and `DREAMVM_LOG` targets.
- [Known limitations](../reference/known-limitations.md): unsupported features
  and pre-1.0 boundaries.
- [Glossary](../reference/glossary.md): BEAM, OTP, Rust, and DREAM terminology.
