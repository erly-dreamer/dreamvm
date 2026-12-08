# DREAM documentation

Run a supervised process in Rust, or call Rust from an Erlang, Elixir, or
Gleam application. If you're evaluating an existing application, the
[feature overview](features.md) and [known limitations](reference/known-limitations.md)
cover the capabilities and dependencies to check first.

## Start here

[Start with DREAM](guides/start/README.md) covers installation and the first
working call. Choose [Start from Rust](guides/start/02-start-from-rust.md)
to build a parcel counter, or [Start from BEAM](guides/start/03-start-from-beam.md)
to run a test that calls Rust from your language.

## Guides by topic

| Task | Guide |
| --- | --- |
| Install the SDK or CLI and run a starter | [Getting started](guides/start/README.md) |
| Design a mailbox protocol and restart a failed worker | [Actors](guides/actors/README.md) |
| Call between languages and bring an existing Rustler extension | [Combine Rust and BEAM](guides/polyglot/README.md) |
| Save state by key and recover it on the next call | [Durable grains](guides/grains/README.md) |
| Connect nodes, choose a transport, and move a grain | [Distribution](guides/distribution/README.md) |
| Compare results with stock Erlang/OTP and replay failures | [Testing and simulation](guides/testing-and-sim/README.md) |
| Find a slow worker or trace the messages behind a crash | [Observability and debugging](guides/observability-and-debugging/README.md) |
| Package an executable, test its startup, and run a release | [Build and operations](guides/build-and-ops/README.md) |
| Run a tenant's rules under resource limits | [Sandboxing](guides/sandboxing.md) |
| Read BEAM files and wire formats without starting a VM | [Standalone erly crates](guides/standalone-erly-crates.md) |
| Bound a queue, implement a store, or replay a failure in CI | [Cookbook](guides/cookbook/README.md) |
| Mount a Phoenix LiveView written in Rust | [Rust LiveView guide](https://github.com/erly-dreamer/dreamvm-liveview/blob/main/docs/guides/liveview/README.md) |

## Concepts and reference

The [concepts](concepts/README.md) explain what a process owns, how
supervisors respond to failure, and where the isolation boundaries lie.
Use the [reference](reference/README.md) for SDK contracts, CLI arguments,
configuration keys, and compatibility details.

## Examples

The [example catalog](../examples/README.md) pairs each runnable project
with its languages and the chapter that explains it.

## Contributing

Start with the [contributor setup](../CONTRIBUTING.md) to build the workspace
and run its checks. The [contributor documentation](contributing/README.md)
covers the architecture and how changes are reviewed.
