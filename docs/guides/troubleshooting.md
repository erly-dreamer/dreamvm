# Troubleshooting

This page covers the problems that show up while building DREAM, assembling an
application, and running one for the first time. For a node that is already
running and misbehaving in production, use the
[diagnostic runbook](../reference/operations/diagnostics.md), which is organised by symptom.

## Building DREAM

### The build cannot find `erly-*` or `dreamvm` crates

`erly-*` and `dreamvm-*` crates live together in this single `dreamvm`
source workspace under `crates/`. When depending on `dreamvm` from an external
Cargo manifest, point your path dependency at `<dreamvm-checkout>/crates/dreamvm`
(or `crates/erly-*` for standalone foundation crates).

### A toolchain is missing or the wrong version

DREAM pins Rust, Erlang, Elixir, and Gleam. Install them all with:

```console
mise install
mise current
```

`mise current` shows what is actually active, which is the thing to check when
a build fails in a way that suggests the wrong compiler.

Two pins have to agree: `rust-toolchain.toml` is the value of record for the
Rust compiler, and `mise.toml` carries a matching entry. If `mise` sets
`RUSTUP_TOOLCHAIN`, it overrides `rust-toolchain.toml` silently, so when the
compiler is not the one you expect, check both.

### The default build wants Erlang and Elixir

That is expected. The default CLI build compiles the Erlang and Elixir standard
libraries *into* the binary, so those toolchains are needed at build time. The
resulting executable needs neither at run time.

A Rust-only application avoids this entirely by disabling default features and
enabling `actors` (or `actors` + `cluster` for TCP Erlang distribution). For a
minimal embedded BEAM interpreter without Tokio or fibers, use `beam-core`;
use the default `full` profile for OTP, Elixir, Cranelift JIT, and I/O.

### `just preflight` fails before running any tests

Preflight checks its prerequisites first and fails rather than skipping
coverage. Run `mise install` and try again; on a fresh checkout that is usually
all that is needed. `cargo xtask check-preflight-prerequisites` reports exactly
which prerequisite is missing.

## Compiling against the SDK

### A `#[bif]` fails to compile with a missing `__BIF_MODULE`

The function has no BEAM module. Either name one for the whole crate with
`bif_module!("my_module");`, or set it on the individual function with a
`module = "my_module"` key in its `#[bif(...)]` attribute.

### A `#[bif]` reports an unknown key or rejects `schedule`

The `#[bif(...)]` attribute accepts `module`, `name`, `arity`, `typed`,
`schedule`, `capability`, `visibility`, `wants_process`, and `charge_owner`;
anything else fails with `unknown #[bif] key` (static `cost = ...` was replaced
by automatic adaptive reduction accounting).

`schedule = "dirty_cpu"` and `schedule = "dirty_io"` require `typed`:

- **Untyped `#[bif]`** runs on normal scheduler threads (rejecting `schedule`)
  and yields cooperatively through `env.suspend(...)` when needed. A stateless
  callback takes `&mut BifCtx` and `&[BifVal]`; a callback that needs ETS,
  resources, or other VM services takes `&mut BifEnv` instead.
- **Typed `#[bif(module = "...", typed, schedule = "dirty_cpu" | "dirty_io")]`**
  offloads functions taking owned types (`Bytes`, `String`, `Vec<u8>`) to the
  blocking dirty pool and rejects borrowed `&str`, `&[u8]`, `&mut BifCtx`, or
  `&mut BifEnv` parameters at compile time.

### A type will not encode or decode

Every type crossing the boundary needs `Encode`, `Decode`, or both, and so does
every field inside it. If a field is a `Vec<u8>` that should be a binary, use
`Bytes`: `Vec<u8>` encodes as a list of integers, which is valid but rarely
what you meant.

### `ProcessExit` is not found

Process bodies return `Result<(), ProcessExit>`, and `ProcessExit` is in the
prelude, so `use dreamvm::prelude::*;` is usually the fix.

## Assembling an application

### `dream.toml` is rejected with an unknown field

Every section in unified `dream.toml` (`[project]`, `[rust]`, `[build]`,
`[dev]`, `[vm]`, `[limits]`, `[node]`, `[logging]`, `[observability]`) rejects
unknown keys immediately so typos fail before compilation or boot. Two common
mistakes:

- Putting Rust `dependencies` inside `[rust]` is rejected: crate dependencies
  belong in `Cargo.toml` and lock in `Cargo.lock`, while `[rust]` only
  configures how DREAM invokes Cargo (`manifest`, `packages`, `features`,
  `companion_modules`).
- Top-level `[runtime]` and `[native]` sections do not exist in unified
  `dream.toml`; place runtime and BEAM producer settings under `[project]` and
  Cargo settings under `[rust]`. Run `dreamvm config check` and
  `dreamvm config effective` to inspect winning keys and provenance.

```toml
[project]
name = "my_app"
runtime = "elixir"
beam = { kind = "mix" }

[rust]
manifest = "native/Cargo.toml"
companion_modules = ["Elixir.MyApp.Native"]

[build]
codegen = "jit"
```

### A native crate is not linked

`dreamvm build` auto-discovers `native/Cargo.toml`, `native/service/Cargo.toml`,
or root `Cargo.toml` unless `[rust] manifest` is set explicitly, and links
workspace library crates that depend on `dreamvm`, `dreamvm-liveview`, or
`rustler`. Check that the crate has a `[lib]` target and appears in the
workspace members (or set `[rust] manifest` and `[rust] packages` explicitly).

### The build resolves different dependency versions than expected

Pass `--locked` to `dreamvm build` so Cargo and your BEAM build tool require
the committed `Cargo.lock` and BEAM lockfiles (`mix.lock`, `rebar.lock`,
`manifest.toml`) instead of re-resolving. Use it in CI for the same reason you
use `cargo build --locked`.

## Starting a VM

### `Vm::start` fails or the VM has no BEAM code

`VmConfig::new()` starts with an *empty* code path. A BEAM-capable build still
has to be told where the libraries are:

```rust
# use dreamvm::prelude::*;
# let otp_root = std::path::PathBuf::from("/opt/otp");
let config = VmConfig::new().library_dir(otp_root.join("lib"));
# let _ = config;
```

An application that must be running before your code starts is named with
`VmConfig::start_application`, which starts it and its dependencies during
boot, as `application:ensure_all_started/1` does.

If the application should not need BEAM code at all, use the native-only
feature set and skip this.

### `TestVmError::NoOtpRoot` in a test

OTP discovery failed. The typed error exists so a test can tell a missing
toolchain apart from a failure in the code under test. Treat it as an
environment problem, not a test failure.

### `SpawnError::ThreadPoolSaturated`

You reached the thread-process ceiling. Either raise it with
`VmConfig::new().thread_ceiling(n)`, or use an async process instead: thread
processes are meant to be scarce, and needing many usually means the work does
not really block. See [Process homes](process-homes.md).

### `SpawnError::VmStopped` or `AtomInternError::VmStopped`

The VM is shutting down or already stopped. Operations are refused rather than
queued once ingress closes. Check the ownership: the `Vm` value owns the VM's
lifetime, and dropping it tears the VM down even if `Node` handles still exist.

## Calling across the boundary

### A call returns `Timeout`

The callee did not reply within the deadline. Distinguish three causes before
raising the timeout: the process may be dead (a monitor tells you), its mailbox
may be backed up (`process_info(Pid, [message_queue_len])`), or a handler may
be blocking the scheduler it shares with others.

Raising the timeout only helps the second case, and only if the backlog is
temporary.

### `ImportError::Undef`

The target module or function does not exist in the running VM. Check that the
module is loaded and the function exported, that an Elixir module carries its
`Elixir.` prefix, and that the arity matches (a typed import's arity comes
from its parameter count).

### `ImportError::Unavailable`

This VM has no BEAM engine, so there is nothing to call. The build selected a
Rust-only profile (`actors` or `actors` + `cluster`) without `beam-core` or
the default `full` profile.

### Messages arrive as `Delivery::Foreign`

The term matched neither an OTP envelope nor your protocol, so DREAM handed it
back whole rather than dropping it. Usually the sender's shape and the
receiver's type disagree: check whether the type is `#[term(tuple)]` on one
side and a map on the other.

This is a normal thing to receive, not necessarily a bug: any process may send
any term to any mailbox.

### A `global` or `via` destination fails to resolve

These destinations resolve by running the registry's `whereis_name/1` in BEAM
code. A native-only runtime has no BEAM engine, so a call or send returns
`CallError::Resolve` or `SendError::Resolve` wrapping
`ResolveError::Eval { source, .. }` with `EvalError::Unavailable` as its
source. A registry that answers `undefined` returns `ResolveError::NotPid`.
Direct pids and registered names work in every runtime.

### A send to another node returns `RemoteUnsupported`

The VM has no distribution, so only its own node is reachable.
`NodeDestError::RemoteUnsupported` names the registered name and node, and
`NodeDestError::RemotePidUnsupported` the pid. Run the VM as a distributed
node to reach other nodes.

### Calling a Captured Rust Fun raises `callback_*`

Captured Rust Funs (`Node::fun`, `Node::fun_async`, `Node::fun_mut`,
`Node::fun_once`, and `Node::with_callback_scope`) raise explicit atoms in the
caller when a custody or lifetime rule is violated:

- `error:callback_busy`: recursive re-entry into an active `Node::fun_mut`
  closure while its state is already borrowed;
- `error:callback_poisoned`: calling a `Node::fun_mut` closure after a prior
  invocation panicked;
- `error:callback_consumed`: calling a `Node::fun_once` closure a second time
  after its body was already admitted;
- `error:callback_closed`: calling a closure revoked via `FunControl::close()`,
  escaped past `Node::with_callback_scope`, or decoded from `LOCAL_EXT` bytes
  after its last strong owner was collected;
- `error:callback_unavailable`: calling a closure sent across Erlang
  distribution onto a foreign node.

### `dreamvm_sim:*` returns `{error, not_in_simulation}`

The `dreamvm_sim` fault-injection and virtual-clock module is active only inside
`MultiNodeSimCluster` and `dreamvm test --sim`. Calling it on a normal
`RealDriver` node returns `{error, not_in_simulation}` (and `false` from
`dreamvm_sim:is_active/0`).

## Running a node

### The node will not start, or cannot join a cluster

The [diagnostic runbook](../reference/operations/diagnostics.md) covers these by symptom.
Start with `dreamvm doctor` to check the installation, and `dreamvm daemon
--config dream.toml --check` to validate configuration without starting
anything.

### Distribution handshake fails with `Invalid challenge reply` after passing `-setcookie`

Check whether `-setcookie` was supplied more than once (for example, once in
`ERL_FLAGS` and once on the command line or `vm.args`, even with identical
values). Matching OTP's `auth:init_setcookie/3`, duplicate `-setcookie` flags
are ignored and the node silently falls back to `$HOME/.erlang.cookie`. Pass
`-setcookie` from exactly one source.

### Rust panics do not crash the VM

Working as intended. A panic in a native process is caught and converted into
an exit with reason `{rust_panic, Message}` in every process home. That process
dies and the VM keeps running. Look for the exit in your logs or supervisor reports rather than
expecting a process abort. See
[Errors and process lifecycle](errors-and-lifecycle.md).

### Behaviour differs from Erlang/OTP

That is a bug unless it is documented as an additive extension. Keep the
smallest reproducer, run it on both DREAM and the pinned OTP release, and check
[OTP parity gaps](../reference/otp-parity-gaps.md) and the
[compatibility matrix](../reference/beam-compat-matrix.md) to see whether it is already
known.

## What to read next

- [Diagnostic runbook](../reference/operations/diagnostics.md): symptom-first triage for a
  running node.
- [Known limitations](../reference/known-limitations.md): what is not supported yet.
- [Glossary](../reference/glossary.md): unfamiliar terms.
