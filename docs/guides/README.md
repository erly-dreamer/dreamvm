# Guides

Choose the outcome you want. Most of DREAM's worked paths live as runnable
examples in [`examples/`](../../examples/) and as task pages in the
[Rust and BEAM interop guide](../rust-interop/README.md). The indexes below
route to the right page for each outcome, then add the concepts and options
needed to adapt it.

## Cross the Rust and BEAM boundary

New to DREAM? Start here. These two pages explain how the boundary works in
each direction, at the level you need before choosing an API.

- [Call BEAM code from Rust](calling-beam-from-rust.md) — run Erlang, Elixir,
  or Gleam functions from Rust and get typed values back.
- [Call Rust from BEAM code](calling-rust-from-beam.md) — expose Rust as an
  ordinary module function or an ordinary process.

Most applications do both, and the two directions share the same terms, pids,
and processes.

## Test across the boundary

- [Test from Rust](testing-from-rust.md) — Rust `#[test]` functions that run
  real BEAM code, control time, and stand up a hermetic in-process cluster with
  deterministic node failure and network faults.
- [Test from Erlang, Elixir, or Gleam](testing-from-beam.md) — ExUnit, EUnit,
  and Common Test suites against Rust services, plus comparing DREAM with
  standard Erlang/OTP.

## Start from Rust

- [Run a typed Rust service](../../examples/native-counter/) if you want a
  Rust value to participate in DREAM's process model.
- [Supervise native Rust processes](../../examples/native-supervision/) without
  loading a BEAM application.
- [Embed DREAM in a Tokio application](../../examples/tokio-host/) when Rust
  owns the executable and async runtime.
- [Embed a BEAM application](../../examples/embedded-rules/) or
  [an Elixir application](../../examples/embedded-elixir/) in a Rust binary.
- [Choose a Rust process home](../../examples/process-homes/) when deciding
  which VM and scheduler own a native process.
- [Call Erlang and Elixir functions](../../examples/calling-beam/) from a Rust
  program through typed imports and dynamic eval.
- Read [Coming from Rust](../rust-interop/11-coming-from-rust.md) for the BEAM
  vocabulary behind these examples.

## Start from Erlang, Elixir, or Gleam

- [Add Rust to a rebar3 application](../../examples/erlang-interop/).
- [Supervise a Rust service from Elixir](../../examples/supervised-counter/).
- [Add Rust to a Gleam application](../../examples/gleam-interop/).
- [Test Erlang and Rust together](../../examples/interop-testing/), then
  [Test from Erlang, Elixir, or Gleam](testing-from-beam.md) for a BEAM-side
  suite.
- Read [Coming from Erlang or Elixir](../rust-interop/12-coming-from-erlang.md)
  for the Rust ownership and API vocabulary used by DREAM.

## Write BEAM-callable Rust

- Start with [Call Rust from BEAM code](calling-rust-from-beam.md) if you have
  not written native Rust for DREAM before; it explains the function-versus-
  process choice and how Rust reaches the running system.
- [Choose Rustler or DREAM-native](rustler-vs-native.md) before writing a native
  function. DREAM-native is the default; use the shim when the same Rust source
  must also run on standard Erlang/OTP.
- [Choose a native-function authoring path](../rust-interop/19-native-functions.md)
  for DREAM-native Rust or an existing Rustler crate.
- [Write a DREAM-native extension](../../examples/native-extension/) when you
  control the Rust source and want DREAM's native API.
- [Check Rustler source compatibility](../../examples/ported-nif/) when you need
  one supported Rust source tree to build for both Erlang/OTP and DREAM.
- Use the [Rust interop cookbook](../rust-interop/cookbook.md) for focused
  process, messaging, and embedding recipes.

## Assemble and operate an application

- [Install DREAM](../install.md) and check the
  [known limitations](../known-limitations.md).
- [Embed DREAM](../rust-interop/14-embedding.md) or create a
  [Mix release](../mix-release-guide.md).
- Follow the [deployment guide](../deploy-guide.md), then use the
  [diagnostic runbook](../diagnostic-runbook.md) and
  [observability guide](../operator-observability.md) in operation.

For exact commands and configuration fields, continue to the
[reference index](../reference/README.md). For explanations of the process
model and interoperability choices, continue to the
[concepts index](../concepts/README.md).
