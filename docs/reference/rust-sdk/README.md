# Rust SDK contract reference

The precise behaviour of DREAM's public Rust SDK (`dreamvm`): errors, edge
cases, cancellation boundaries, and exact semantics. Each page here pairs with
a task-shaped [guide](../../guides/README.md) that teaches the same subject;
read the guide first unless you already know what you are looking for. The
[concepts index](../../concepts/README.md) lists the pairings.

DREAM lets Rust, Erlang, Elixir, and Gleam code use the same pids, mailboxes,
links, monitors, registered names, and supervision protocols under `Apache-2.0`.
Rust application code depends on the `dreamvm` crate.

## Try a Rust service

From a DREAM source checkout, run the native counter:

```console
cargo run --manifest-path examples/native-counter/Cargo.toml
```

This example needs only Rust. It starts a VM, spawns a typed service, makes two
calls, and shuts the VM down cleanly. Its manifest selects the Rust-only
`actors` profile (`default-features = false, features = ["actors"]`), so it
links neither the BEAM bytecode engine nor `corosensei` fibers.

The same behavior is covered by an automated test:

```console
cargo test --manifest-path examples/native-counter/Cargo.toml
```

After [installing `dreamvm`](../../guides/install.md), you can generate a
standalone project with the same setup:

```console
dreamvm new --native sample-service
cd sample-service
cargo test
```

The generated project keeps the matching SDK sources under `.dreamvm/source`.

## Choose what the binary can run

The unified `dreamvm` crate organizes dependencies around four primary
compilation profiles (`actors`, `actors + cluster`, `beam-core`, and `full`):

| Profile | What it includes | Choose it when |
| --- | --- | --- |
| `actors` (`default-features = false, features = ["actors"]`) | Native pids, mailboxes, links, monitors, supervision, and Tokio/thread process homes (Rust-only build; add `fiber` or `grains` as needed) | The application uses DREAM's process model purely from Rust on one node |
| `actors, cluster` (`default-features = false, features = ["actors", "cluster"]`) | Pure-Rust actors plus TCP Erlang distribution and cluster supervision (Rust-only over TCP; `tls`/`quic` opt-in) | Pure-Rust services need multi-node Erlang clustering over TCP, mTLS, or QUIC |
| `beam-core` (`default-features = false, features = ["beam-core"]`) | Synchronous, Tokio-free BEAM interpreter and `ScriptSandbox` (synchronous BEAM isolates, `PrevalidatedBootImage`, safe `zlib-rs`; add `aot` for `.text` AOT execution) | The application embeds sandboxed `.beam` rules, CLI plugins, or AOT images |
| `full` (default features) | Native processes, full OTP 29 + Elixir BEAM execution, Cranelift JIT, I/O, crypto, mTLS distribution, and Rustler SDK | The application runs full Erlang, Elixir, Gleam, or Phoenix workloads |

Runtime-installed compiled Rust process factories support
`dreamvm_native:spawn_link/2,3`. Linked `#[bif]` functions and supported Rustler callbacks let BEAM code call
application Rust functions. Rustler wrappers activate those callbacks during
module load.

The feature set controls what is compiled into the binary. It does not decide
what a particular VM loads. A Rust-only build has no BEAM engine. In a
BEAM-capable build, `VmConfig::new()` still starts with an empty BEAM code
path. The application adds a runtime bundle or filesystem library directories
and chooses which applications to start. See [Embedding DREAM](embedding.md)
for host-owned VMs and [Building a mixed application](assembly.md) for
redistributed executables.

## Learn the four main concepts

- `Vm` owns one running VM and its shutdown. Several `Vm` instances can run in
  one OS process with separate VM state.
- `Node` is the cloneable host-side handle for spawning processes, making
  calls, and sending messages. BEAM-capable builds also use it to evaluate
  loaded modules.
- A native process has an ordinary pid and mailbox. Its *process home* chooses
  where its Rust body executes: Tokio, a bounded OS thread, or a scheduler
  fiber. The home does not change its BEAM-visible identity.
- `ProcessHandle` keeps host-side routing attached to the VM that created the
  process. `handle.pid()` retains that exact identity; use `handle.beam_pid()`
  only when a protocol explicitly needs a canonical pid.

The [process homes guide](process-homes.md) explains the execution tradeoffs.
[Coming from Rust](../../guides/coming-from-rust.md) walks through the SDK from
startup to testing.

## Own the VM and runtime

`Vm` is the application owner. Call `Vm::stop` for a bounded graceful drain;
dropping it performs immediate teardown. `Node` and `ProcessHandle` are
non-owning routes into that VM. They are cheap to clone, and dropping them does
not stop a process or keep the VM alive.

Each VM creates and owns a Tokio runtime by default. A Tokio application can
lend its runtime with `VmConfig::tokio_handle`; the borrowed runtime must
outlive the VM and DREAM never shuts it down. The host declares its own Tokio
dependency because the SDK does not re-export Tokio. See
[Embedding DREAM](embedding.md) for the async lifecycle and multiple-VM
ownership rules.

Async operations clean up according to what they own. Cancelling a spawn reaps
an unclaimed child. Cancelling `Node::call` or a process wait removes
caller-side reply or monitor state without stopping the target. A dispatched
`AsyncCtx::call` retires its alias and monitor while keeping the caller and
target service alive. A dispatched apply or generated process import keeps its
existing process-terminal cancellation policy. Cancelling a
send before VM ingress accepts it sends nothing; an accepted message cannot be
recalled. Once
`Vm::stop` is polled, shutdown continues even if its awaiting task is
cancelled. [Failures and cancellation](lifecycle.md) lists the exact commit
boundary for each operation family.

## Pick the first API

| Start with | When it fits |
| --- | --- |
| `TypedGenServer` | A stateful service with typed calls, casts, or info messages |
| `GrainSpec` / `SyncGrainSpec` | An identity-addressed virtual actor (`{GrainType, GrainId}`) with lazy activation, epoch-fenced durability, `CallChain` reentrancy, and idle passivation |
| `ProcessSpec::async_task` | A receive loop that uses async Rust libraries or I/O |
| `ProcessSpec::thread` | Blocking, thread-affine, or FFI work |
| `ProcessSpec::fiber` | A short sequential receive loop that should park on the VM scheduler |
| `#[bif]` | A short operation that belongs inside one BEAM function call |
| `ScriptSandbox` | Synchronous, Tokio-free BEAM rule evaluation under `SandboxSurface` and memory/fuel quotas |

`TypedGenServer` is usually the easiest starting point for a service. The three
`ProcessSpec` constructors create the same kind of process in different
execution homes. A BIF is different: it runs as part of its BEAM caller and
does not receive a new pid or mailbox.
[Writing native functions](native-functions.md) covers the DREAM-native and
Rustler authoring paths.

## Choose an example

For Rust-only applications:

- [Native counter](../../../examples/native-counter) is the smallest typed
  service.
- [Tokio host](../../../examples/tokio-host) lends an application's existing
  Tokio runtime to DREAM.
- [Native supervision](../../../examples/native-supervision) restarts a failed
  Rust worker behind a registered name.
- [Process homes](../../../examples/process-homes) compares async, thread, and
  fiber receive loops.
- [Durable grains](../../../examples/durable-grains) runs an identity-addressed
  payment ledger saga with `CallChain` transfers, `FsWalGrainStore` journal
  effect replay, `RequestId` deduplication, reminders, and schema upcasting.

For mixed Rust and BEAM applications:

- [Calling BEAM](../../../examples/calling-beam) calls Erlang and Elixir
  functions from Rust through typed imports and dynamic eval.
- [Embedded rules](../../../examples/embedded-rules) compiles and packages an
  Erlang application from a Rust build. Async and Thread callers, a borrowed
  service initializer, and serialized service actions use generated process
  imports with a linked Rust function and shared mailbox and dictionary.
- [Embedded Elixir](../../../examples/embedded-elixir) boots and reloads Elixir
  from a Rust application.
- [Script sandbox](../../../examples/script-sandbox) evaluates compiled Erlang
  rules synchronously under `beam-core`, `SandboxSurface::PureScript`, fuel
  limits, and memory quotas with zero Tokio dependency.

For extensions and tests:

- [Native functions](native-functions.md) explains authoring, codecs, module activation, and
  scheduling for BEAM-callable Rust functions.
- [Rustler NIF oracle](../../../acceptance/rustler_oracle/) assembles a linked Rustler
  application and compares its probes with stock OTP using the same source.
- [Testing from Rust](../../guides/testing-from-rust.md) and
  [testing from BEAM](../../guides/testing-from-beam.md) cover the two
  test-side workflows, including hermetic clusters and seed-deterministic
  scheduling.
- [Interop testing](../../../examples/interop-testing) exercises an Erlang
  caller and Rust service in one live VM, then shows the fixture-and-oracle
  path for compatibility tests.

The runnable SDK examples above have automated coverage, and the
[Rustler NIF oracle](../../../acceptance/rustler_oracle/) retains DREAM's
shared-source stock OTP differential corpus.

## Continue by task

- [Coming from Rust](../../guides/coming-from-rust.md)
- [Coming from Erlang or Elixir](../../guides/coming-from-beam.md)
- [Terms and codecs](terms-and-codec.md)
- [Messaging](messaging.md)
- [Failures and cancellation](lifecycle.md)
- [Calling BEAM from Rust](imports.md)
- [Virtual actors and durable grains](grains.md) (paired with the [durable grains guide](../../guides/durable-grains.md))
- [Script sandbox and isolates](sandbox.md) (paired with the [script sandbox guide](../../guides/script-sandbox.md))
- [Phoenix LiveView components](liveview.md) (paired with the [Phoenix and LiveView guide](../../guides/phoenix-liveview.md))
- [Writing native functions](native-functions.md)
- [Dev reload and listener handoff](dev-reload.md)
- [Observability and diagnostics](observability.md)
- [Keeping supported Rustler source](rustler-functions.md)
- [Using Rustler resources](rustler-resources.md)
- [Using Serde in a Rustler-compatible NIF](rustler-serde.md)
- [Rust process recipes](../../guides/cookbook.md)
- [Performance at the boundary](performance.md)
- [Known limitations](../known-limitations.md)

Crate rustdoc is the authority for an item's current signature, errors, and
cancellation behavior. See the
[Rust SDK surface inventory](surface-inventory.md) for the generated listing of
exported public items.
