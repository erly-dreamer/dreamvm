# Changelog

All notable user-facing changes to DREAM will be documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
DREAM is in pre-1.0 (`0.1.0-dev`) development; public release entries begin
with the first public release. Prior internal milestones remain in Git history
and annotated tags.

## [Unreleased]

Current `0.1.0-dev` capabilities (see [docs/features.md](docs/features.md) for
examples and starting links, and
[docs/reference/known-limitations.md](docs/reference/known-limitations.md) for
current boundaries):

- **Supervised Rust actors and process homes:** `actors` profile with PIDs,
  mailboxes, typed request/reply services (`TypedGenServer`), links, monitors,
  supervision trees, and `Async`, `Thread`, and optional `Fiber` homes.
- **Durable virtual actors (grains):** identity-addressed grains across Rust,
  Elixir (`DreamVM.Grain`), and Erlang (`:dreamvm_grain`) with lazy activation,
  idle passivation, call-chain reentrancy, write-ahead journaling, effect
  replay, durable reminders, and schema upcasting.
- **Polyglot BEAM and Rust interop:** OTP 29.1.2, Elixir 1.20.5, and Gleam
  1.19.2 execution, typed `#[beam_module]` imports, `#[bif(typed)]` callbacks,
  static Rustler 0.37.4 source compatibility for supported APIs
  ([Rustler compatibility report](docs/reference/rustler-compatibility-report.md)),
  captured Rust funs, and typed Rust LiveViews (`dreamvm-liveview`).
- **In-process sandboxing:** synchronous `ScriptSandbox` and multi-process
  `VmIsolate` execution on `beam-core` with capability rings, reduction fuel,
  memory and atom caps, virtual I/O, and audit sinks.
- **Execution, packaging, and developer tooling:** tiered Cranelift JIT, AOT
  compilation, `dreamvm.toml` project builds (`dreamvm build`), live polyglot
  reload (`dreamvm dev`), multi-node TCP/mTLS/QUIC clustering, single-thread
  deterministic simulation (`dreamvm test --sim`), time-travel DAP debugging,
  and 14 standalone `erly-*` foundation crates.
