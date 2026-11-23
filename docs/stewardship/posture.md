# Project posture

## What DREAM is

DREAM is a BEAM-compatible virtual machine implemented in Rust on erly
primitives. It runs Erlang and Elixir applications, participates in
Erlang distribution, and lets native Rust processes use BEAM process
semantics. It is a new implementation, not a port of the C BEAM.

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

DREAM is in pre-0.1 (`0.1.0-dev`) development toward its first public release
series; earlier internal milestones are archived in `CHANGELOG.md` and annotated
tags. The [roadmap](../design/roadmap.md) describes the current release outcome,
and ADR 0007 defines the later 1.0 stability commitment.

Before 1.0, the better API design wins and obsolete variants are removed.
BEAM-observable behavior does not receive the same freedom: compatibility is a
standing requirement throughout development.

## Configuration defaults

Defaults aim at the broadly useful OTP-faithful experience while respecting
accepted backend and packaging decisions. Capabilities that require curated C
dependencies remain explicit until their ADRs are amended; documentation must
not describe an intended future package as today's manifest behavior.

- The shipped `dreamvm` binary enables the JIT, the arena collector, the tuned
  allocator, and the embedded OTP/Elixir runtime by default (ADR 0024).
- The C-backed regex and crypto tails do **not** currently follow that rule.
  ADRs 0026 and 0027 define `c-openssl` and `c-pcre2` as additive default-off
  features, and the stock CLI does not forward them. A future full-parity
  distribution feature needs an explicit packaging design and any necessary
  ADR amendment; it is not a bare default-feature edit.
- The `dreamvm-native` embedding crate keeps a compiles-anywhere default so
  `cargo add` succeeds without a system C toolchain; the C-backed tails remain
  explicit feature opt-ins and a conservative interpreter is a `safe` opt-out.
- Advanced-customization knobs are welcome, but the default is chosen for the
  majority, not the cautious minority.

The current parity defaults and their remaining work live in
[`otp-parity-gaps.md`](../reference/otp-parity-gaps.md).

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
