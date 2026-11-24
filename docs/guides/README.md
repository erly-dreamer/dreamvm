# Guides

These pages walk through building with DREAM, from a first Rust service to a
deployed BEAM application. Each page names the current runnable path and
identifies unfinished native integration where it affects that workflow.

If you are still deciding whether DREAM fits your problem, read
[Why DREAM](../concepts/why-dream.md) first. If you want the ideas rather than the
steps, the [concepts index](../concepts/README.md) explains the process model,
the codec, and the interop choices. Unfamiliar terms are defined in the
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
[Gleam](gleam-with-rust.md) guide for current BEAM assembly and Rust embedding.
Continue with [typed imports](imports.md) and
[application assembly](assembly.md).

## Start here

- [Getting the source](getting-the-source.md): clone both repositories, install
  the pinned toolchains, and run something. Start here on a fresh machine.
- [Your first DREAM service](getting-started.md): define a typed protocol,
  implement a gen server in Rust, start the VM, and call it. Start here if you
  have not written DREAM code before.
- [The `dreamvm` CLI](dreamvm-cli.md): create, build, run, and diagnose
  projects, and use DREAM as a drop-in `erl`, `mix`, or `iex`.
- [Interactive development and hot reload](dev-workflow-and-hot-reload.md):
  reload Elixir, Erlang, Gleam, Rustler NIFs, `dreamvm-native` services,
  `config/*.exs`, and dependencies live with `dreamvm dev`.
- [Install DREAM](install.md) and read the
  [known limitations](../reference/known-limitations.md) before you invest much.
- [Troubleshooting](troubleshooting.md) when a build, an assembly, or a first
  run does not work.

## Cross the Rust and BEAM boundary

These pages explain how the boundary works in each direction, at the level you
need before choosing an API. Most applications use both directions, and the two
share the same terms, pids, and processes.

- [Call BEAM code from Rust](calling-beam-from-rust.md): run Erlang, Elixir, or
  Gleam functions from Rust and get typed values back.
- [Call Rust from BEAM code](calling-rust-from-beam.md): link lexical application callbacks and
  activate supported Rustler wrappers.
- [Typed imports](imports.md): declare stable, checked Rust signatures for the
  BEAM functions you call often.
- [Native functions](native-functions.md): selected `#[bif]` codec and resource
  evidence, scheduling rules, and deployment status.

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
- [Durable virtual actors (grains)](durable-grains.md): identity-addressed
  Rust `GrainSpec`, Tokio-free `SyncGrainSpec`, and Elixir or Erlang
  `dreamvm_grain` modules with fenced storage, causal `CallChain` reentrancy,
  and deterministic journal replay.
- [Shared state](shared-state.md): where data lives when processes share no
  memory — owner processes, ETS, `persistent_term`, and what Rust can reach.
- [OTP applications](otp-applications.md): the runtime unit that `--start`,
  `[[applications]]`, and `#[app_env]` all refer to.

## Add Rust to a BEAM project

- [Elixir with Rust](elixir-with-rust.md): run Elixir from a Rust host and
  assemble a Mix application.
- [Erlang with Rust](erlang-with-rust.md): call Erlang from Rust and assemble a
  rebar3 application.
- [Gleam with Rust](gleam-with-rust.md): package Gleam BEAM code and call it
  from Rust.
- [Move a hot path to Rust](move-a-hot-path-to-rust.md): reimplement one slow
  function in Rust without changing its callers, and prove it returns the same
  answers.
- [Phoenix and LiveView](phoenix-liveview.md): write a typed Rust counter
  view or run the Elixir Phoenix acceptance application.
- [Migrating Rustler NIFs](migrating-nifs.md): preserve a stock OTP oracle and
  plan a selected port.
- [Rustler or DREAM-native?](rustler-vs-native.md): the detailed comparison
  behind that choice. DREAM-native is the default; the shim is for source that
  must also build on standard Erlang/OTP.

## Add BEAM to a Rust project

- [Embedding DREAM](embedding.md): keep your `main()`, your CLI, and your Tokio
  runtime, and run the VM inside your application.
- [Run untrusted BEAM scripts in `ScriptSandbox`](script-sandbox.md): evaluate
  compiled Erlang or Elixir rules synchronously on the calling thread with
  strict capability, fuel, atom, and memory bounds and zero Tokio dependency.
- [Application assembly](assembly.md): describe a mixed application in
  `dream.build.toml` and assemble it into one standalone executable.

## Test

- [Test from Rust](testing-from-rust.md): Rust `#[test]` functions that run
  real BEAM code, control time, and stand up a hermetic in-process cluster with
  deterministic node failure and network faults.
- [Test from Erlang, Elixir, or Gleam](testing-from-beam.md): ExUnit, EUnit,
  and Common Test on DREAM with pinned OTP comparisons.
- [Deterministic simulation](deterministic-simulation.md): multi-node virtual-clock
  simulation, `SimNetFabric` partitions, `ddmin` counterexample shrinking, and
  `dreamvm test --sim`.
- [Acceptance testing](acceptance-testing.md): full-stack tests that build a
  real executable and drive it from outside.

## Ship and operate

- [Deployment](deployment.md): run a long-lived node, package a Mix release,
  and check installation health.
- [Distributed clusters](distributed-clusters.md): node names, cookies, EPMD,
  and the clustered registries `pg` and `global`.
- [Observability](observability.md): logging, flight rings, wait profiles,
  native state inspection, tiered CBOR snapshots, and health probes.
- [Debugging across BEAM and Rust](debugging.md): `ShadowRing` tail-call
  history, stitched four-language stacktraces, copy-on-write breakpoints, DAP,
  and `dreamvm mcp`.
- [Performance and scheduling](performance.md): reductions, process-home
  tradeoffs, message shape, and how to benchmark honestly.
- [Troubleshooting](troubleshooting.md): build, assembly, and first-run
  failures.

Each of these hands off to a longer operator reference —
[deployment](../reference/operations/deployment.md), [Mix releases](../reference/operations/mix-releases.md),
[observability](../reference/operations/observability.md),
[VM tuning](../reference/operations/vm-tuning.md), [profiling](../reference/operations/profiling.md), and the
[diagnostic runbook](../reference/operations/diagnostics.md). The
[reference index](../reference/README.md) lists them all.

## Worked examples

The runnable examples under [`examples/`](../../examples/) name the checked
behavior they teach. The ported-NIF directory is retained as a stock OTP
oracle. The [project README](../../README.md) routes by outcome.

For exact commands and configuration fields, continue to the
[reference index](../reference/README.md). Each guide above has a matching
contract page under [`reference/rust-sdk/`](../reference/rust-sdk/README.md) that specifies
errors and edge cases in full; the [concepts index](../concepts/README.md)
pairs them up.
