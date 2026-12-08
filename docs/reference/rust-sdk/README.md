# Rust SDK contract reference

This directory specifies the exact contracts of DREAM's public Rust SDK
(`dreamvm`): type signatures, error enums, cancellation commit boundaries, and
scheduling rules.

Each contract page pairs with a task-oriented walkthrough under
[Guides](../../guides/README.md) and the mental models under
[Concepts](../../concepts/README.md). For a high-level overview of capabilities
and Cargo compilation profiles, start with [DREAM features](../../features.md)
and the [project README](../../../README.md). For runnable multi-file projects,
see [Examples](../../../examples/README.md).

## Pick the starting API

| Surface | When it fits | Contract page |
| --- | --- | --- |
| `TypedGenServer` | Stateful request/reply service handling typed calls, casts, or info messages | [Process homes](process-homes.md) |
| `GrainSpec` / `SyncGrainSpec` | Key-addressed stateful entities (`{GrainType, GrainId}`) activated on demand, persisted across restarts, and passivated when idle (with epoch fencing and `CallChain` reentrancy) | [Virtual actors (`dreamvm::grain`)](grains.md) |
| `ProcessSpec::async_task` | Receive loop that awaits Tokio timers, sockets, or async Rust libraries | [Process homes](process-homes.md) |
| `ProcessSpec::thread` | Blocking, thread-affine, or synchronous FFI receive loop under `thread_ceiling` | [Process homes](process-homes.md) |
| `ProcessSpec::fiber` | Sequential receive loop running on a scheduler coroutine stack | [Process homes](process-homes.md) |
| `#[bif]` | Short operation running inside the calling BEAM process (or offloaded via `schedule = "dirty_cpu"` / `"dirty_io"`) | [Native functions](native-functions.md) |
| `ScriptSandbox` / `VmIsolate` | Synchronous on-thread BEAM rule evaluation or multi-process capability-gated isolates under fuel and memory quotas | [Script sandbox and isolates](sandbox.md) |

BEAM callers start registered Rust services with
`dreamvm_native:spawn_link/2,3` (`DreamVM.Native.spawn_link/2,3` in Elixir) and
invoke linked `#[bif]` or supported Rustler functions as ordinary module exports.

## Contract pages by topic

### Embedding, assembly, and lifecycle

- [Embed DREAM in a Rust application](embedding.md) (paired with the [embedding guide](../../guides/start/02-start-from-rust.md) and [ownership and lifetime](../../concepts/ownership-and-lifetime.md))
- [Build a mixed Rust and BEAM application](assembly.md) (paired with the [assembly guide](../../guides/build-and-ops/01-single-binary-and-snapshots.md) and [configuration reference](../configuration.md))
- [Dev reload and listener handoff](dev-reload.md) (paired with [interactive development and hot reload](../../guides/polyglot/06-dev-reload-lints-and-specs.md))
- [Failures, exits, and cancellation](lifecycle.md) (paired with [supervision and failure](../../guides/actors/03-supervision-and-failure.md))

### Processes, protocols, and interop

- [Choose where native Rust runs](process-homes.md) (paired with the [process homes guide](../../guides/actors/04-process-homes.md))
- [Terms and the Rust codec](terms-and-codec.md) (paired with [messages and terms](../../guides/actors/02-messages-terms-and-codecs.md))
- [Messaging between Rust and BEAM processes](messaging.md) (paired with the [messaging guide](../../guides/actors/01-why-processes-and-first-actor.md))
- [Calling BEAM functions from Rust](imports.md) (paired with [calling BEAM from Rust](../../guides/polyglot/03-calling-beam-from-rust.md))
- [Write Rust functions that BEAM code can call](native-functions.md) (paired with [calling Rust from BEAM](../../guides/polyglot/01-rust-bifs-for-beam.md))

### Specialized runtimes and compatibility

- [Virtual actors (`dreamvm::grain`)](grains.md) (paired with the [durable grains guide](../../guides/grains/README.md))
- [Script sandbox and isolates](sandbox.md) (paired with the [script sandbox guide](../../guides/sandboxing.md))
- [Phoenix LiveView Rust SDK](https://github.com/erly-dreamer/dreamvm-liveview/blob/main/docs/reference/rust-sdk/liveview.md) for the separate `dreamvm-liveview = "0.1"` crate
- [Keep supported Rustler source](rustler-functions.md) (paired with [migrating NIFs](../../guides/polyglot/07-migrating-rustler-nifs.md))
- [Keep Rustler resources](rustler-resources.md)
- [Use Serde values in a Rustler-compatible NIF](rustler-serde.md)

### Diagnostics, performance, and inventory

- [Observing native processes](observability.md) (paired with the [observability guide](../../guides/observability-and-debugging/01-metrics-logging-and-top.md))
- [Performance at the Rust and BEAM boundary](performance.md) (paired with the [performance guide](../../guides/observability-and-debugging/02-profiling-and-tuning.md))
- [Public API surface inventory](surface-inventory.md) (generated listing of exported public items and BEAM extension verbs)
- [Known limitations](../known-limitations.md)

Crate rustdoc is the authority for each item's exact signature, feature gates,
and error variants.
