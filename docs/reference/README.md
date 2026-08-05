# Reference

Precise, current contracts: commands, configuration fields, compatibility
status, and operational behavior. Reference pages answer "what exactly does
this do?" — start with a [guide](../guides/README.md) if you want a worked path
instead.

Some pages still live at the `docs/` root rather than in this directory; the
links below are the canonical index either way.

## Commands and configuration

- [CLI reference](../dreamvm-cli-help.md) — every `dreamvm` subcommand, its
  options, and its exit status.
- [`dream.toml` schema](../dream-toml-schema.md) — every configuration field
  for a running VM.
- [VM tuning](../vm-tuning-guide.md) — `vm.args` flags and settings that affect
  scheduling, memory, and distribution.
- [Native Rust lints](../rust-interop/13-lints.md) — every `dreamvm lint`
  finding and why it exists.

## Compatibility

- [BEAM compatibility matrix](../beam-compat-matrix.md) — per-module coverage
  status for the OTP standard library and the Elixir stack.
- [OTP parity gaps](../otp-parity-gaps.md) — the register of every known
  behavioral difference from the pinned OTP release, and how each is tracked.
- [Known limitations](../known-limitations.md) — user-visible gaps, including
  what is not supported at all.
- [Rustler compatibility report](rustler-compatibility-report.md) — which
  Rustler surfaces the shim supports.

## Operations

- [Deployment](../deploy-guide.md) — process contract, `systemd`, Kubernetes.
- [Mix releases](../mix-release-guide.md) — running an existing release tree.
- [Operator observability](../operator-observability.md) — logging, event
  buffer, crashdumps, probes.
- [Diagnostic runbook](../diagnostic-runbook.md) — symptom-first triage.
- [Profiling](../profilers-guide.md) — the OTP profilers that work on DREAM.

## Installation

- [Installing DREAM](../install.md) — build requirements and the supported
  path.

## Internal contracts

Generated or maintainer-facing records, listed here because they describe the
current tree rather than a plan:

- [Native cost declaration census](native-cost-census.md)
- [Rust SDK surface inventory](../rust-interop/16-surface-inventory.md)

## Also

- [Glossary](../glossary.md) — terms used across all of these.
- [Rust SDK contract pages](../rust-interop/README.md) — the detailed behavior
  of each part of the Rust API.
