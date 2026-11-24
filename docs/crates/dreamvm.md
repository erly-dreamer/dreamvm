# `dreamvm`

Layer: 16 (`crates/xtask/src/check_layers.rs`; architectural Layer 10).

## Purpose

`dreamvm` is DREAM's flagship public Rust SDK and embeddable BEAM virtual machine
facade (`publish = true`, `#![forbid(unsafe_code)]`). Applications depend on
`dreamvm` as their single entry crate to run supervised Rust actors, join
multi-node Erlang clusters, embed sandboxed BEAM isolates and `.rodata` boot
snapshots, or assemble polyglot Rust, Erlang, Elixir, and Gleam services.

## Canonical compilation profiles

`dreamvm` exposes four composable compilation profiles:

1. **`actors`** (`default-features = false, features = ["actors"]`): pure-Rust
   local supervised actors, `TypedGenServer`, `AsyncTask` and `Thread` process
   homes, links, monitors, timers, and `Resource<T>` lifecycles with zero `.beam`
   bytecode loader or interpreter crates (`0` `dreamvm-core-exec`, `0`
   `dreamvm-core-code`), zero `corosensei`, and zero C dependencies.
2. **`actors,cluster`** (`default-features = false, features = ["actors", "cluster"]`):
   adds multi-node Erlang distribution (`NamedVm`, `VmCluster`, `NodeDest`,
   EPMD, remote links/monitors/calls) over [`dreamvm-cluster`](dreamvm-cluster.md)
   with zero `.beam` loader/interpreter crates and zero `ring` / C dependencies on
   plaintext TCP (`tls` and `quic` opt into PEM mTLS/TLS and multi-stream QUIC).
3. **`beam-core`** (`default-features = false, features = ["beam-core"]`): minimal
   embedded and sandboxed BEAM bytecode interpreter (`embed::SnapshotVm`,
   `embed::IsolateConfig`, `embed::PrevalidatedBootImage`, `#[bif]`) with
   `tokio` off, `corosensei` off, and `ring` off.
4. **`full`** (default): complete OTP 29 and Elixir runtime support, Cranelift
   JIT and `.text` AOT execution, stackful `fiber` coroutines, `ets`, `io`,
   `crypto`, `tls`, `cluster`, `grains`, `config`, `logging`, `rustler-compat`,
   and `dev-reload` (`mobile-aot`, `beam-std`, `native-processes`, `beam`,
   `distribution`, `dist-tls`, `dist-quic`, and `server` presets remain
   available).

## Public surface

`dreamvm` organizes its public API into focused modules documented in
`docs/reference/rust-sdk/surface-inventory.md` (`cargo xtask surface-inventory`):

- `prelude`: common authoring traits, types, and derives (`Vm`, `VmConfig`,
  `Node`, `ProcessHandle`, `TypedGenServer`, `HandleCall`, `AsyncHandleCall`,
  `ServiceSpec`, `SupervisorSpec`, `Encode`, `Decode`, `Request`, `OwnedTerm`,
  `Atom`, `Pid`, `Ref`).
- `embed`: VM configuration, scheduler topology, slice preemption policies,
  runtime and application bundles (`beam-core`), `.rodata` boot snapshots
  (`PrevalidatedBootImage`, `SnapshotVm`), sandboxed isolates (`IsolateConfig`,
  `IsolateMemoryQuota`, `IsolateFuelBudget`, `VirtualIoRealm`, `IsolateBridge`),
  and distributed node wrappers (`NamedVm`, `VmCluster` under `cluster`).
- `process`: process homes (`AsyncCtx`, `ThreadCtx`, `Fiber` under `fiber`),
  typed and raw services, Captured Rust Funs (`Fun`, `CallbackCtx`,
  `CallbackScope`), supervision trees, monitors, links, timers, and `NodeDest`.
- `codec`: `Encode`, `Decode`, `Request`, `OwnedTerm`, `Bytes`, `TermSink`, and
  `TurnDecoder` over [`dreamvm-nif`](dreamvm-nif.md).
- `resources`: `Resource<T>`, `#[resource]`, and owner-scoped lifecycle handles
  over [`dreamvm-resources`](dreamvm-resources.md).
- `imports`: `#[beam_module]` typed cross-language call cohorts and startup
  export verification (`verify_beam_module_exports`).
- `bif` (`beam-core`): `#[bif]`, `#[bif(typed)]`, `#[bif_module]`, `BifCtx`, and
  `CoreBifEnv`.
- `introspection`: `MemoryStats`, `ProcessSummary`, `SupervisorChildStatus`, and
  `NodeInfo`.
- `dev` (`actors` or `dev-reload`): `SCM_RIGHTS` / `LISTEN_FDS` listener handoff
  and reload outcome types.
- `grain` (`grains`, on in `full` and composable with `actors`, `actors,cluster`,
  and Tokio-free `beam-core`): location-transparent virtual actors (`GrainSpec`,
  `GrainCtx`, `GrainRef`, `SyncGrainSpec`, `SyncGrainCtx`, `SyncGrainRef`,
  `GrainOptions`, `GrainStorageAdapter`, `InMemoryGrainStore`,
  `FsWalGrainStore`, `MergeFn`, and `enable_cluster_grains` under `cluster`).
- `sandbox` (`beam-core`): synchronous Tokio-free `ScriptSandbox` and
  capability-gated multi-tenant isolates.
- `register_service!`: link-time registration for Rust services started by BEAM
  supervisors via `dreamvm:spawn_native/2,3`.

## Out of domain

- Runtime implementation of process homes, `CoreVm`, `isolate`, `snapshot`,
  `config`, `logging`, and `dev_reload` lives in
  [`dreamvm-host-runtime`](dreamvm-host-runtime.md).
- Erlang distribution wire framing and node coordination live in
  [`dreamvm-cluster`](dreamvm-cluster.md).
- Workstation CLI subcommands (`new`, `init`, `build`, `dev`, `lint`, `debug`,
  `mcp`) live in [`dreamvm-cli`](dreamvm-cli.md), and deployed binary launchers
  live in [`dreamvm-runner`](dreamvm-runner.md).
- Test-only helpers (`LiveVm`, `SimVm`, `TestCluster`, `OtpOracle`, `replay`)
  live in [`dreamvm-test`](dreamvm-test.md).

## Verification

```console
cargo nextest run -p dreamvm
cargo xtask check-sdk-consumer
cargo xtask surface-inventory
```

See [Architecture](../design/architecture.md) for the crate layer map and
[Documentation](../stewardship/documentation.md) for public rustdoc standards.
