# Guides

These pages walk through building with DREAM, from a first Rust service to a
deployed BEAM application.

If you are still deciding whether DREAM fits your problem, read
[Why DREAM](../concepts/why-dream.md) first. If you want the ideas rather than
the steps, the [concepts index](../concepts/README.md) explains the process
model, the codec, and the interop choices. Unfamiliar terms are defined in the
[glossary](../reference/glossary.md).

## Two tracks

The full list below is a catalogue. If you would rather be handed an order,
take the track that matches what you already know. Five pages each, and they
converge.

**You know Rust, and BEAM is new.** Start at
[Coming from Rust](coming-from-rust.md) for the vocabulary, then
[your first DREAM service](getting-started.md),
[messages and terms](messages-and-terms.md),
[process homes](process-homes.md), and
[supervision](supervision.md).

**You know Erlang, Elixir, or Gleam, and Rust is new.** Start at
[Coming from Erlang or Elixir](coming-from-beam.md), then use the
[Elixir](elixir-with-rust.md), [Erlang](erlang-with-rust.md), or
[Gleam](gleam-with-rust.md) guide for BEAM assembly and Rust interop. Continue
with [typed imports](imports.md) and [application assembly](assembly.md).

## Start here

- [Install DREAM](install.md): clone the source, install the pinned toolchains,
  build `dreamvm`, put it on `PATH`, and check your setup with `dreamvm doctor`.
- [Your first DREAM service](getting-started.md): define a typed protocol,
  implement a gen server in Rust, start the VM, and call it. Start here if you
  have not written DREAM code before.
- [Configuring DREAM with `dream.toml`](configuration.md): initialize unified
  project, build, profile, target, and VM configuration with `dreamvm init` and
  inspect effective provenance.
- [The `dreamvm` CLI](dreamvm-cli.md): create, build, run, and diagnose
  projects, and use DREAM as a drop-in `erl`, `mix`, or `iex`.
- [Interactive development and hot reload](dev-workflow-and-hot-reload.md):
  reload Elixir, Erlang, Gleam, Rustler NIFs, `dreamvm` services,
  `config/*.exs`, and dependencies live with `dreamvm dev`.
- [Troubleshooting](troubleshooting.md) when a build, an assembly, or a first
  run does not work, and [known limitations](../reference/known-limitations.md)
  before evaluating a deployment.

## Cross the Rust and BEAM boundary

These pages explain how the boundary works in each direction, at the level you
need before choosing an API. Most applications use both directions, and the two
share the same terms, pids, and processes.

- [Call BEAM code from Rust](calling-beam-from-rust.md): run Erlang, Elixir, or
  Gleam functions from Rust and get typed values back.
- [Call Rust from BEAM code](calling-rust-from-beam.md): link Rust application
  functions, move a hot BEAM path to Rust, and activate supported Rustler
  wrappers.
- [Typed imports](imports.md): declare stable, checked Rust signatures for the
  BEAM functions you call often.
- [Native functions](native-functions.md): write `#[bif]` and `#[bif(typed)]`
  functions with typed arguments, dirty scheduling, native resources, and OTP
  behaviour callbacks.

## Build processes and protocols

- [Messages and terms](messages-and-terms.md): map Rust structs and enums onto
  BEAM maps, tuples, and atoms with `Encode` and `Decode`.
- [Messaging](messaging.md): calls, casts, plain sends, replies, and how a
  typed receive handles messages that do not match your protocol.
- [Process homes](process-homes.md): choose between async, thread, and fiber
  processes, and understand what each one may and may not block.
- [Environment and suspension](env-and-suspend.md): reach VM services from a
  handler, and move long or blocking work off the scheduler.
- [Errors and process lifecycle](errors-and-lifecycle.md): panics, exit
  reasons, links, monitors, trapped exits, and graceful shutdown.
- [Supervision](supervision.md): restart policies, child specs, registered
  names, and dynamic children for native Rust processes.
- [Durable virtual actors (grains)](durable-grains.md): build keyed stateful
  entities in Rust, Elixir, or Erlang that wake on demand, survive crashes with
  deterministic side-effect replay, and run durable reminders.
- [Shared state](shared-state.md): where data lives when processes share no
  memory (owner processes, ETS, `persistent_term`, and what Rust can reach).
- [OTP applications](otp-applications.md): the runtime unit that `--start`,
  `[[project.applications]]`, and `#[app_env]` all refer to.
- [Rust process recipes](cookbook.md): focused process, messaging, and
  embedding patterns.

## Add Rust to a BEAM project

- [Elixir with Rust](elixir-with-rust.md): run Elixir from a Rust host,
  assemble a Mix application, and link Rust functions or services.
- [Erlang with Rust](erlang-with-rust.md): call Erlang from Rust, assemble a
  rebar3 application, and start Rust services from Erlang.
- [Gleam with Rust](gleam-with-rust.md): package Gleam BEAM code, call it from
  Rust, and supervise Rust services from Gleam.
- [Phoenix and LiveView](phoenix-liveview.md): write a typed Rust LiveView or
  run the Elixir Phoenix acceptance application.
- [Migrating Rustler NIFs](migrating-nifs.md): choose between DREAM-native
  functions and the Rustler 0.37.4 shim, compare against a stock OTP oracle,
  and author custom tracer NIFs.

## Add BEAM to a Rust project

- [Embedding DREAM](embedding.md): keep your `main()`, your CLI, and your Tokio
  runtime, and run the VM inside your application.
- [Run untrusted BEAM scripts in `ScriptSandbox`](script-sandbox.md): evaluate
  compiled Erlang or Elixir rules synchronously on the calling thread with
  strict capability, fuel, atom, and memory bounds and zero Tokio dependency.
- [Application assembly](assembly.md): describe a mixed application in unified
  `dream.toml` and assemble it into one standalone executable with JIT, AOT,
  or tree-shaking.

## Test

- [Test from Rust](testing-from-rust.md): Rust `#[test]` functions that run
  real BEAM code, control time, and stand up a hermetic in-process cluster with
  deterministic node failure and network faults.
- [Test from Erlang, Elixir, or Gleam](testing-from-beam.md): ExUnit, EUnit,
  Common Test, and Gleam suites on DREAM with pinned OTP comparisons.
- [Deterministic simulation](deterministic-simulation.md): run multi-node
  clusters on one thread with virtual time, fault injection, automatic
  counterexample shrinking, and `dreamvm test --sim`.
- [Acceptance testing](acceptance-testing.md): full-stack tests that build a
  real executable and drive it from outside.

## Ship and operate

- [Deployment](deployment.md): run a long-lived node, package a Mix release,
  and check installation health.
- [Distributed clusters](distributed-clusters.md): node names, cookies, EPMD,
  distributed applications, Mnesia, and the clustered registries `pg` and
  `global`.
- [Observability](observability.md): logging, flight rings, wait profiles,
  native state inspection, tiered CBOR snapshots, and health probes.
- [Debugging across BEAM and Rust](debugging.md): tail-call history, stitched
  multi-language stacktraces, copy-on-write breakpoints, DAP time-travel, and
  `dreamvm mcp`.
- [Performance and scheduling](performance.md): reductions, process-home
  tradeoffs, message shape, and how to benchmark accurately.
- [Troubleshooting](troubleshooting.md): build, assembly, and first-run
  failures.

Each of these hands off to a longer operator reference:
[deployment](../reference/operations/deployment.md),
[Mix releases](../reference/operations/mix-releases.md),
[observability](../reference/operations/observability.md),
[VM tuning](../reference/operations/vm-tuning.md),
[profiling](../reference/operations/profiling.md), and the
[diagnostic runbook](../reference/operations/diagnostics.md). The
[reference index](../reference/README.md) lists them all.

## Worked examples

The runnable examples under [`examples/`](../../examples/) name the checked
behavior they teach, and [`acceptance/rustler_oracle/`](../../acceptance/rustler_oracle/)
provides shared-source Rustler verification on both stock OTP and DREAM. The
[project README](../../README.md) routes by outcome.

For exact commands and configuration fields, continue to the
[reference index](../reference/README.md). Each guide above has a matching
contract page under [`reference/rust-sdk/`](../reference/rust-sdk/README.md)
that specifies errors and edge cases in full; the
[concepts index](../concepts/README.md) pairs them up.
