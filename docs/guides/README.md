# Guides

These guides walk through building, testing, and operating applications with
DREAM, from a first typed Rust service to mixed Elixir, Erlang, Gleam, and Rust
binaries.

For a quick tour of every capability with runnable excerpts, start at the
[features overview](../features.md). For core mental models, see the
[concepts index](../concepts/README.md), and check the
[glossary](../reference/glossary.md) whenever a BEAM or Rust term is unfamiliar.

## Pick a track

- **You know Rust, and BEAM is new:** start at
  [Coming from Rust](coming-from-rust.md) for the vocabulary bridge, then work
  through [your first DREAM service](getting-started.md),
  [messages and terms](messages-and-terms.md),
  [process homes](process-homes.md), and [supervision](supervision.md).
- **You know Elixir, Erlang, or Gleam, and Rust is new:** start at
  [Coming from Erlang, Elixir, or Gleam](coming-from-beam.md), pick your
  language page ([Elixir](elixir-with-rust.md),
  [Erlang](erlang-with-rust.md), or [Gleam](gleam-with-rust.md)), then read
  [calling Rust from BEAM](calling-rust-from-beam.md) and
  [application assembly](assembly.md).
- **You want standalone BEAM parsers or wire codecs in pure Rust:** jump to
  [Standalone `erly-*` crates](standalone-erly-crates.md).

## Start here

- [Start with DREAM](start/README.md): step-by-step installation, Rust
  vocabulary bridge and first supervised service, and troubleshooting for common
  newcomer errors.
- [Install DREAM](install.md): install pinned toolchains with `mise`, build
  `dreamvm` from source and add it to `PATH`, create `erl`/`iex`/`mix` toolchain
  launchers with `dreamvm link`, and verify with `dreamvm doctor`.
- [Your first DREAM service](getting-started.md): build, run, and test a typed
  token-bucket rate limiter (`01-rust-rate-limiter`) with `dreamvm.toml`,
  `dreamvm run`, and `dreamvm test`.
- [Interactive development and hot reload](dev-workflow-and-hot-reload.md):
  reload Elixir, Erlang, Gleam, LiveView templates, `config/*.exs`, Rustler
  NIFs, and `dreamvm` services live with `dreamvm dev`.
- [Configuration reference (`dreamvm.toml`)](../reference/configuration.md) and
  [`dreamvm` CLI reference](../reference/dreamvm-cli.md): quick-start patterns,
  schema tables, subcommands, and `DREAMVM_*` environment variables.
- [Troubleshooting](troubleshooting.md) and
  [known limitations](../reference/known-limitations.md): common build,
  manifest, startup, and interop issues.

## Build processes, protocols, and grains

- [Actors](actors/README.md) follows a typed request through messaging,
  supervision, process homes, and shared state in Rust, Erlang, and Elixir.
- [Messages and terms](messages-and-terms.md): map Rust structs and enums onto
  BEAM maps, tuples, binaries (`Bytes`), and atoms with `Encode`, `Decode`, and
  `Request`.
- [Messaging](messaging.md): calls, casts, info messages, `Delivery<T>`,
  registered names, buffering early messages until a worker is ready, draining
  mailboxes on shutdown, and sending deferred `ReplyTo` replies.
- [Process homes](process-homes.md): choose between `Async`, `Thread`, and
  `Fiber` homes, reach VM services through `ServiceContext`, and follow
  scheduler yield rules.
- [Errors and process lifecycle](errors-and-lifecycle.md): panic containment,
  `ProcessExit`, links, monitors, `trap_exit`, and graceful `Vm::stop`.
- [Supervision](supervision.md): `SupervisorSpec`, `Child::service` and
  `Child::process`, crash recovery behind registered names, and runtime child
  management.
- [Supervision and failure](actors/03-supervision-and-failure.md): links,
  monitors, structured `{shutdown, Detail}` exits, and supervision trees paired
  across Rust, Erlang, and Elixir.
- [Durable virtual actors (grains)](durable-grains.md): build keyed stateful
  entities in Rust (`GrainSpec`), Elixir (`use DreamVM.Grain`), or Erlang
  (`-behaviour(dreamvm_grain)`) with request deduplication, recording external
  side effects once across replays, durable reminders, and evolving persisted
  grain state across versions.
- [Durable grains](grains/README.md): build keyed virtual actors, choose
  in-memory, disk WAL, or custom persistence, and evolve grain schemas across
  deployments.
- [Shared state](shared-state.md): owner processes, ETS and `persistent_term`
  via typed imports, and atomic shared Rust memory.

## Combine Rust, Elixir, Erlang, and Gleam

Follow [the polyglot chapters](polyglot/README.md) to export Rust functions,
invoke callbacks on the same PID, call compiled BEAM code from Rust, supervise
Rust workers from Elixir, Erlang, or Gleam, reload mixed projects and check
boundaries with `dreamvm dev` and `dreamvm check`, or migrate existing Rustler
NIFs.

- [Elixir with Rust](elixir-with-rust.md): supervise Rust services with
  `DreamVM.Native.spawn_link/2,3`, build Elixir grains, and mount Rust
  LiveViews.
- [Erlang with Rust](erlang-with-rust.md): supervise Rust workers with
  `dreamvm_native:spawn_link/2,3`, verify `-spec` contracts, and simulate
  `rebar3` clusters.
- [Gleam with Rust](gleam-with-rust.md): exchange `#[term(tuple)]` records and
  supervise Rust workers from Gleam and `gleam_otp`.
- [Call BEAM code from Rust](calling-beam-from-rust.md): call Erlang, Elixir,
  and Gleam functions with `#[beam_module]` / `#[import]`, `Node::eval`, and
  `apply`.
- [Call Rust from BEAM code](calling-rust-from-beam.md): write `#[bif]`
  functions, offload work to `dirty_cpu` / `dirty_io`, and declare
  `companion_modules`.
- [Migrating Rustler NIFs](migrating-nifs.md): compile existing Rustler `0.37.4`
  crates statically into DREAM and compare against stock OTP.
- [Phoenix and Rust LiveView](https://github.com/erly-dreamer/dreamvm-liveview/blob/main/docs/guides/phoenix-liveview.md) shows how to mount typed views
  from `dreamvm-liveview = "0.1"` with `DreamVM.LiveView.Adapter`.
- [Embedding DREAM](embedding.md): embed `Vm` inside a Rust binary that owns
  `main()` and Tokio, using `VmConfig::from_project()` or `RuntimeBundle`.
- [Run untrusted BEAM scripts in `ScriptSandbox`](script-sandbox.md): evaluate
  compiled Erlang or Elixir rules synchronously on the calling Rust thread with
  capability allowlists, reduction fuel, memory caps, and audit sinks.
- [Standalone `erly-*` crates](standalone-erly-crates.md): parse `.beam`
  containers, ETF payloads, crashdumps, and distribution frames in pure Rust
  without starting a VM.

## Test, package, and operate

- [Test from Rust](testing-from-rust.md): test actors, BEAM modules, virtual
  time, and clusters with `dreamvm-test` (`Vm`, `LiveVm`, `SimVm`, `SimCluster`,
  `TestCluster`, and `OtpOracle`).
- [Test from BEAM](testing-from-beam.md): run ExUnit, EUnit, Common Test, Gleam
  suites, OTP differential checks, and full-stack acceptance suites.
- [Deterministic simulation](deterministic-simulation.md): test multi-node
  clusters on one thread with virtual time, `dreamvm_sim` fault injection, and
  `.sim.cbor` counterexample replay (`dreamvm test --sim`).
- [Application assembly](assembly.md): package Rust and Mix, `rebar3`, or Gleam
  projects from `dreamvm.toml` into `build/<name>` with JIT, AOT, `.rodata`
  boot snapshots, and tree-shaking.
- [Distributed clusters](distributed-clusters.md): node names, cookies, EPMD,
  `NamedVm`, `VmCluster`, `pg`, `global`, and Mnesia.
- [Distribution](distribution/README.md): connect DREAM and stock OTP nodes,
  configure mTLS and QUIC transports, and choose EPMD and container topologies.
- [Testing and simulation](testing-and-sim/README.md): run Rust and BEAM tests,
  advance virtual time, and replay a failing distributed scenario.
- [Observability and debugging](observability-and-debugging/README.md):
  inspect a running node, find where a request spends its time, or replay a
  worker failure from a saved incident.
- [Build and operations](build-and-ops/README.md): package single binaries and
  boot snapshots, tune JIT/AOT codegen and tree-shaking, and run production
  daemons.
- [Cookbook](cookbook/README.md): focused cross-cutting recipes for Axum +
  Tokio embedding, backpressure, custom grain storage, and CI differential
  testing.
- [Performance and scheduling](performance.md): adaptive BIF reductions,
  process-home trade-offs, message batching, and release benchmarking.

For production operations and runtime contracts, continue to
[operations deployment](../reference/operations/deployment.md),
[Mix releases](../reference/operations/mix-releases.md),
[operator observability](../reference/operations/observability.md),
[VM tuning](../reference/operations/vm-tuning.md),
[profiling](../reference/operations/profiling.md), the
[diagnostic runbook](../reference/operations/diagnostics.md), and the
[Rust SDK reference index](../reference/rust-sdk/README.md).

## Runnable examples

Every directory under [`examples/`](../../examples/README.md) (`01-rust-rate-limiter`
through `14-standalone-erly-inspector`) carries a `dreamvm.toml` manifest and
runs out of the box with `dreamvm run` and `dreamvm test`.
