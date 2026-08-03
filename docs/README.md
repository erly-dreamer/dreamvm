# DREAM documentation

Start with the [project README](../README.md) for an overview and a runnable
example. From here, choose the kind of help you need:

- [Guides](guides/README.md) walk through complete Rust-first, BEAM-first,
  native-extension, assembly, and operations tasks.
- [Concepts](concepts/README.md) build the process, ownership, messaging, and
  native-code mental models behind those tasks.
- [Reference](reference/README.md) gives exact commands, configuration,
  compatibility, support, and operational contracts.
- [What works end-to-end today](what-works.md) lists the verified scenarios
  (Phoenix LiveView cluster, Mix release, Rust and BEAM interop) and the test
  or example that proves each.

The [Rust and BEAM interoperability guide](rust-interop/README.md) is the
full public path for mixed-language applications. Its
[Rust-first](rust-interop/11-coming-from-rust.md) and
[BEAM-first](rust-interop/12-coming-from-erlang.md) entry points explain the
vocabulary each audience is least likely to know.

## Contribute and understand the implementation

The rest of the tree is written primarily for maintainers and contributors:

- [Contributing guide](../CONTRIBUTING.md)
- [Architecture](design/01-architecture.md), the target
  [runtime authority protocols](design/runtime-authority-protocols.md), and
  [roadmap](design/02-roadmap.md)
- [Architecture decisions](decisions/README.md)
- [Project stewardship](stewardship/README.md), including the
  [documentation standard](stewardship/documentation.md)
- [Per-crate scope documents](crates/README.md)
- [Performance methods and evidence](perf/README.md)
- [Repository orientation](process/bootstrap.md),
  [current work](process/plan.md), [focused maintainer plans](plans/),
  [backlog](process/backlog.md), and the [working loop](process/loop.md)
- [Checkpoint and restore research contract](design/checkpoint-restore.md), a
  later-wave design rather than a currently supported feature
- [Upstream issues](upstream-issues.md) and
  [ecosystem footguns](upstream-footguns.md)

Public guides may offer these pages as optional deeper reading. A user should
not need the internal plan or a crate scope document to complete a supported
workflow.
