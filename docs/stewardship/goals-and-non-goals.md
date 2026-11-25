# Goals and non-goals

This page names the outcomes DREAM optimizes for and the boundaries it does not
cross. [What works today](../reference/what-works.md) and
[Known limitations](../reference/known-limitations.md) describe current shipped
capabilities; this page owns the durable criteria beneath them.

## Goals

- **BEAM-compatible execution.** A `.beam` file produced by the supported
  Erlang, Elixir, or Gleam toolchain observes the same behavior on DREAM and
  the pinned OTP release unless it opts into an additive DREAM extension.
- **A first-class Rust application API.** Rust services use the same pids,
  mailboxes, links, monitors, exit reasons, and supervision protocols as BEAM
  code through a small public SDK.
- **Complete milestone outcomes.** Advertised workflows run end to end, their
  prerequisites fail clearly when absent, and known limitations are narrow and
  stated plainly.
- **Measured performance.** A performance claim names the workload, baseline,
  measurement method, and acceptable bound. Optimizations must preserve
  correctness and show a relevant improvement.
- **Layered ownership.** Dependencies follow the checked layer graph, and each
  crate has a current scope document before higher layers depend on it.
- **Canonical identities.** Atoms, pids, references, ports, and node names are
  defined once in `erly-symbols`; DREAM may wrap them for VM storage but does
  not fork their identity.
- **Differential compatibility.** Behavior that must match OTP has an oracle or
  other direct comparison against the pinned release.
- **Real fixtures.** Bytecode execution tests use real `.beam` files compiled
  with the pinned toolchain.
- **Pre-1.0 design freedom.** Public APIs may be corrected without deprecation
  cycles or compatibility shims. ADR 0007 owns the later stability sweep.

## Non-goals

- **Porting the C BEAM implementation.** OTP behavior is the reference; its C
  data structures, scheduler internals, and JIT layout are not.
- **Changing canonical BEAM formats.** DREAM does not add private ETF tags,
  `.beam` chunks, or extensions to the OTP distribution wire protocol. A
  separate additive transport may exist only with its own explicit contract;
  it must not masquerade as standard Erlang distribution.
- **Treating in-process VMs as security sandboxes.** VM-owned state provides
  isolation and admission control, not memory, OOM, abort, or native-code
  isolation. Hostile workloads need a process and OS security boundary.
- **Mocking the VM in bytecode tests.** Test helpers may isolate unit-level
  logic, but execution behavior is proved with real bytecode and OTP-backed
  comparisons.
- **Compatibility ceremony before 1.0.** Do not add deprecation layers,
  `#[non_exhaustive]` hardening, or dead variants solely to preserve an earlier
  pre-release API.
- **Reimplementing OTP modules when their bytecode can run.** Native
  replacements are selected for compatibility, integration, or measured
  performance reasons, not because every OTP module needs a Rust twin.
- **Outsourcing VM semantics to a host `erl`.** DREAM may launch ordinary child
  programs and its packaged language tools, but it does not borrow missing BIF
  or VM behavior from an external Erlang runtime.
- **Coverage percentage as an outcome.** Coverage is useful evidence; the goal
  is correct behavior at meaningful boundaries.
- **Refactors without a concrete benefit.** A refactor should fix a defect,
  remove reader cost, improve an API, enable a needed feature, or unlock a
  measured performance change.
- **Speculative extension points.** Generalize an interface when a real
  consumer establishes its requirements. This applies to *internal API
  generalization* only; it must not be read to defer OTP-parity surface.
  Consumer-gating a missing pinned-OTP behaviour is banned (ADR 0005): parity
  gaps are tracked and closed via `docs/reference/otp-parity-gaps.md`, not deferred for
  want of a consumer.
