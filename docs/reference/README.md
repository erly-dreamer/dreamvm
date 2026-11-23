# Reference

Precise, current contracts: commands, configuration fields, compatibility
status, and operational behavior. Reference pages answer "what exactly does
this do?" — start with a [guide](../guides/README.md) if you want a worked path
instead.

## Vocabulary

- [Glossary](glossary.md) — the Rust, BEAM, and DREAM-specific terms these
  pages share.

## Commands and configuration

- [`dreamvm` command reference](dreamvm-cli.md) — every subcommand, its
  options, and its exit status.
- [Unified `dream.toml` configuration](configuration.md) — project, Cargo,
  build, profile, target, and VM runtime configuration plus 8-rung precedence.
- [`dream.toml` schema](dream-toml-schema.md) — every configuration field for a
  running VM.
- [Native Rust lints](native-lints.md) — every `dreamvm lint` finding and why
  it exists.

## Compatibility

Six pages, six different questions:

| Question | Page |
| --- | --- |
| Can I do X today? | [Known limitations](known-limitations.md) |
| Is module X implemented? | [BEAM compatibility matrix](beam-compat-matrix.md) |
| Does DREAM behave like OTP here (open gaps and crash fixes)? | [OTP parity gaps](otp-parity-gaps.md) |
| Where does DREAM intentionally differ in unspecified internals or side effects? | [Intentional implementation-defined differences](otp-implementation-differences.md) |
| What is proven end to end, and by which test? | [What works today](what-works.md) |
| What do the upstream projects' own test suites say? | [Conformance status](conformance/) |

[Conformance status](conformance/) is one generated page per project whose test
suite DREAM runs unmodified against C BEAM — [Erlang/OTP](conformance/otp.md),
[Elixir](conformance/elixir.md), [Phoenix](conformance/phoenix.md). It differs
from the four above by being *measured* rather than written: each page is a
projection of the committed per-case baselines, and the integrity tier fails
when one drifts from them.

- [Rustler compatibility report](rustler-compatibility-report.md) — which
  Rustler surfaces the shim supports.

## Operations

Deeper than the [guides](../guides/README.md), for running DREAM in production.

- [Deployment](operations/deployment.md) — process contract, `systemd`,
  Kubernetes.
- [Mix releases](operations/mix-releases.md) — running an existing release
  tree.
- [Observability](operations/observability.md) — logging, event buffer,
  crashdumps, probes.
- [Diagnostics](operations/diagnostics.md) — symptom-first triage for a running
  node.
- [VM tuning](operations/vm-tuning.md) — `vm.args` flags and settings affecting
  scheduling, memory, and distribution.
- [Profiling](operations/profiling.md) — the OTP profilers that work on DREAM.

## Internal contracts

Generated or maintainer-facing records, listed here because they describe the
current tree rather than a plan:

- [Rust SDK surface inventory](rust-sdk/surface-inventory.md)

## Also

- [Rust SDK contract pages](rust-sdk/README.md) — the detailed behavior of each
  part of the Rust API.
- [Installing DREAM](../guides/install.md) — build requirements and the
  supported path.
