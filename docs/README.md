# DREAM documentation

Start with the [project README](../README.md) for an overview and a runnable
example.

## Build with Rust and BEAM

- [Run the native counter example](../examples/native-counter/)
- [Embed DREAM in a Tokio application](../examples/tokio-host/)
- [Boot and reload Elixir from Rust](../examples/embedded-elixir/)
- [Choose a Rust process home](../examples/process-homes/)
- [Embed a BEAM application in a Rust binary](../examples/embedded-rules/)
- [Write a BEAM-callable Rust extension](../examples/native-extension/)
- [Assemble an Erlang and Rust application](../examples/erlang-interop/)
- [Supervise a Rust service from Elixir](../examples/supervised-counter/)
- [Test Erlang and Rust together](../examples/interop-testing/)
- [Rust and BEAM interoperability](rust-interop/README.md)
- [Coming from Rust](rust-interop/11-coming-from-rust.md)
- [Coming from Erlang or Elixir](rust-interop/12-coming-from-erlang.md)
- [Rust process recipes](rust-interop/cookbook.md)
- [Embedding DREAM](rust-interop/14-embedding.md)
- [Rust SDK surface](rust-interop/16-surface-inventory.md)

## Evaluate and run DREAM

These guides describe the current source distribution, its supported runtime
paths, and the limitations to check before an evaluation.

- [Why DREAM](why-dream.md)
- [Installation](install.md)
- [Known limitations](known-limitations.md)
- [BEAM compatibility](beam-compat-matrix.md)
- [CLI reference](dreamvm-cli-help.md)
- [Configuration](dream-toml-schema.md) and [VM tuning](vm-tuning-guide.md)
- [Deployment](deploy-guide.md), [diagnostics](diagnostic-runbook.md), and
  [observability](operator-observability.md)
- [Mix releases](mix-release-guide.md)

## Understand the project

- [Overview](design/00-overview.md)
- [Architecture](design/01-architecture.md)
- [Roadmap](design/02-roadmap.md)
- [Architecture decisions](decisions/README.md)
- [Project stewardship](stewardship/README.md)
- [Performance work](perf/README.md)

## Contribute

- [Contributing guide](../CONTRIBUTING.md)
- [Agent and maintainer bootstrap](../AGENTS.md)
- [Repository orientation](process/bootstrap.md)
- [Current work](process/plan.md) and [backlog](process/backlog.md)
- [Working loop](process/loop.md)
- [Per-crate scope documents](crates/)
