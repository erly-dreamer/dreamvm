# Project posture

## What DREAM is

DREAM is a BEAM-compatible virtual machine implemented in Rust on erly
primitives. It loads `.beam` files, participates in Erlang distribution, and
lets native Rust processes use BEAM process semantics. It is a new
implementation, not a port of the C BEAM.

Compatibility is the default. Pure BEAM code should observe OTP behavior.
DREAM-specific features such as native Rust processes, typed Rust protocols,
and alternative execution homes are additive.

## Who it serves

- Rust applications that want pids, mailboxes, links, monitors, supervision,
  and optional BEAM execution without replacing their Rust async ecosystem.
- Erlang, Elixir, and Gleam applications that want Rust services to participate
  directly in their process protocols.
- Embedded and redistributed applications that need explicit runtime contents,
  startup, shutdown, and host-resource ownership.
- Maintainers and researchers comparing VM behavior or performance against OTP
  through reproducible fixtures and measurements.

## Current stage

DREAM is pre-1.0. `v0.7.0` is the latest tagged internal milestone, and v0.8 is
finishing the Rust and BEAM interoperability program. The
[roadmap](../design/02-roadmap.md) describes shipped milestones and the current
release outcome. ADR 0007 defines the later 1.0 stability commitment.

Before 1.0, the better API design wins and obsolete variants are removed.
BEAM-observable behavior does not receive the same freedom: compatibility is a
standing requirement throughout development.

## Working disciplines

- Compare BEAM-observable behavior with the pinned OTP release and keep
  deviations visible.
- Enforce the crate layer graph with `cargo xtask check-layers`.
- Keep canonical identity types in `erly-symbols`.
- Give each crate a maintained scope document before higher layers depend on it.
- Use real `.beam` fixtures for bytecode execution tests.
- Verify OTP behavior in source or published documentation rather than relying
  on memory.
- Charge and yield long-running VM work through the reduction or continuation
  mechanisms owned by the runtime.
- Attach performance claims to reproducible workloads and measurements.

## What DREAM is not

- It is not a collection of unrelated runtime primitives; that is erly's role.
- It is not a general polyglot VM. It runs BEAM bytecode and native Rust
  processes with an explicit interop contract.
- It is not an in-process hostile-code sandbox.
- It is not an alternative language ecosystem. Erlang, Elixir, Gleam, OTP
  formats, and BEAM tooling remain first-class compatibility targets.
