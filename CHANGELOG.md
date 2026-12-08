# Changelog

DREAM's public release history follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

## [0.1.0] - 2026-12-08

### Added

- Run supervised actors in a Rust application with the `actors` feature.
  Give each worker a mailbox, send typed requests with `TypedGenServer`, and
  use links and monitors to react to exits. Workers can run as async tasks,
  on dedicated threads, or on fibers.
- Call Erlang, Elixir, and Gleam modules from Rust with `#[beam_module]`, or
  expose Rust functions to BEAM callers with `#[bif(typed)]`. The reference
  toolchains are Erlang/OTP 29.1.2, Elixir 1.20.5, and Gleam 1.19.2.
  Rust closures can travel as callable BEAM values. Native extensions can use
  the supported [Rustler 0.37.4 APIs](docs/reference/rustler-compatibility-report.md),
  and `dreamvm-liveview` supports typed Rust LiveViews.
- Give a durable grain a stable key in Rust, Elixir, or Erlang. With a
  durable store, an idle worker can release its memory and restore state on
  the next call. Grains support call-chain reentrancy, write-ahead journaling,
  effect replay, durable reminders, and schema upgrades.
- Run BEAM bytecode under an in-process capability policy with `ScriptSandbox`
  or `VmIsolate`. Set execution, memory, and atom budgets, supply virtual I/O,
  and record host access through an audit sink.
- Assemble mixed-language applications with `dreamvm build`, reload changes
  with `dreamvm dev`, and choose just-in-time or ahead-of-time native
  compilation. Nodes can communicate over TCP, mutual TLS, or QUIC.
- Test against the reference Erlang VM, run deterministic simulations with
  `dreamvm test --sim`, and step through recorded execution in a debugger that
  speaks the Debug Adapter Protocol.
- Use the 15 standalone `erly-*` crates from Rust. They include
  `erly-beam` for compiled modules, `erly-etf` for encoded Erlang terms,
  and `erly-pcre2` for PCRE2-compatible regular expressions.

Explore the [feature guide](docs/features.md) for examples and the
[known limitations](docs/reference/known-limitations.md) for platform and
compatibility details.
