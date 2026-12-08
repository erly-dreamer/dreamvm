# Reference

Precise, current contracts: commands, configuration fields, compatibility
status, and operational behavior. Reference pages answer "what exactly does
this do?" Start with a [guide](../guides/README.md) if you want a worked path
instead.

## Vocabulary

- [Glossary](glossary.md): the Rust, BEAM, and DREAM-specific terms these
  pages share.

## Commands and configuration

- [`dreamvm` command reference](dreamvm-cli.md): every subcommand, its
  options, and its exit status.
- [Unified `dreamvm.toml` configuration](configuration.md): project, Cargo,
  build, profile, target, simulation, and VM runtime configuration plus 8-rung
  precedence.
- [Native Rust lints](native-lints.md): every `dreamvm check --lint` finding
  and why it exists.

## Compatibility

Six pages, six different questions:

| Question | Page |
| --- | --- |
| What can DREAM do today, with runnable examples? | [DREAM features](../features.md) |
| Can I do X today? | [Known limitations](known-limitations.md) |
| Is module X implemented? | [BEAM compatibility matrix](beam-compat-matrix.md) |
| Does DREAM behave like OTP here (open gaps and crash fixes)? | [OTP parity gaps](otp-parity-gaps.md) |
| Where does DREAM intentionally differ in unspecified internals or side effects? | [Intentional implementation-defined differences](otp-implementation-differences.md) |
| What do the upstream projects' own test suites say? | [Conformance status](conformance/) |

[Conformance status](conformance/) tracks upstream test suites run against
DREAM: [Erlang/OTP](conformance/otp.md), [Elixir](conformance/elixir.md),
[Phoenix](conformance/phoenix.md), and [Gleam](conformance/gleam.md). Unlike
the hand-written compatibility pages above, the OTP, Elixir, and Phoenix pages
are generated projections of committed per-case baselines, and the integrity
checks fail when a page drifts from them.

- [Rustler compatibility report](rustler-compatibility-report.md): how to
  inspect linked Rustler surfaces in an assembled executable.
- [Rustler shim compatibility ledger](rustler-shim-ledger.md): item-by-item
  Rustler 0.37.4 surface coverage and permanent boundaries.

## Operations

Deeper than the [guides](../guides/README.md), for running DREAM in production.

- [Deployment](operations/deployment.md): process contract, `systemd`,
  Kubernetes, and distributed pods.
- [Mix releases](operations/mix-releases.md): running an existing release
  tree.
- [Observability](operations/observability.md): logging, event buffer,
  crashdumps, probes, and `os_mon`.
- [Diagnostics](operations/diagnostics.md): symptom-first triage for a running
  node.
- [VM tuning](operations/vm-tuning.md): `vm.args` flags and settings affecting
  scheduling, memory, and distribution.
- [Profiling](operations/profiling.md): the OTP profilers and Linux `perf`
  workflows that work on DREAM.

## Public API surface

Generated records describing the current public crate API surface:

- [Rust SDK surface inventory](rust-sdk/surface-inventory.md)

## Also

- [Rust SDK contract pages](rust-sdk/README.md): the detailed behavior of each
  part of the Rust API.
- [Installing DREAM](../guides/start/01-install.md): build requirements and the
  supported path.
