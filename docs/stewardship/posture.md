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
series; prior internal milestones remain in Git history and annotated tags,
while public release history begins in `CHANGELOG.md` with the first public
release. [Features](../features.md) and
[Known limitations](../reference/known-limitations.md) describe current
capabilities, and ADR 0007 defines the later 1.0 stability commitment.

Before 1.0, the better API design wins and obsolete variants are removed.
BEAM-observable behavior does not receive the same freedom: compatibility is a
standing requirement throughout development.

## Configuration defaults

Defaults aim at the broadly useful OTP-faithful experience while giving Rust
embedders clean, additive Cargo profiles on the unified `dreamvm` crate.
Capabilities that require curated C dependencies remain explicit until their
ADRs are amended; documentation must not describe an intended future package as
today's manifest behavior.

- The unified `dreamvm` crate exposes four primary compilation profiles:
  - `actors`: local supervised Rust processes, mailboxes, links, monitors, and
    Tokio async/thread homes (add `fiber` for coroutine fibers, `grains` for
    durable virtual actors).
  - `actors,cluster`: adds multi-node Erlang distribution over pure-Rust TCP
    (with `tls` and `quic` opt-in).
  - `beam-core`: embeds the synchronous, Tokio-free BEAM interpreter and
    `ScriptSandbox` for evaluating compiled `.beam` modules.
  - `full` (default): enables the complete OTP 29 and Elixir runtime, Cranelift
    JIT and AOT compilation, `fiber`, `cluster`, `grains`, `tls`, `dev-reload`,
    and Rustler compatibility.
- Requiring a C toolchain for the default `full` profile (`ring`, `zstd`,
  `jemalloc`) while `actors` and `beam-core` compile with Rust alone is the
  intended posture.
- The shipped `dreamvm` CLI binary enables the JIT, the arena collector, the
  tuned allocator, and the embedded OTP/Elixir runtime by default (ADR 0024).
- Regular expressions (`re`) run natively in safe pure Rust via `erly-pcre2` in
  every BEAM profile (including `beam-core` and `PureScript`) with no C
  toolchain requirement (ADR 0067). The C-backed crypto tail (`c-openssl`)
  remains an additive default-off feature (ADRs 0026 and 0047) that
  `dreamvm-cli` forwards on explicit Cargo feature opt-in. A future full-parity
  default distribution needs an explicit packaging design and any necessary ADR
  amendment.
- Advanced-customization knobs are welcome, but the default is chosen for the
  majority, not the cautious minority.

The current parity defaults and their remaining work live in
[`otp-parity-gaps.md`](../reference/otp-parity-gaps.md).

## Self-standing crate voice

Describe standalone `erly-*` crates and pure-Rust `dreamvm` profiles positively
on their own merits by what they let a developer build. Do not couple standalone
library identities to the BEAM VM, and do not lead public documentation or
examples with defensive disclaimers such as "zero BEAM / zero JIT / zero C
deps". When build dependencies or C-toolchain requirements matter for packaging,
state them matter-of-factly in a reference table or footnote.

A prerequisite or a capability boundary is not a disclaimer. Saying "needs no
Erlang installation" or "`actors` does not run `.beam` files or include ETS,
ports, or code loading" gives a reader facts they choose by; state them once,
plainly. What to avoid is offering a list of negated internals as a selling
point.

## Full-vertical surface completeness

A user-facing capability (such as durable grains, script sandboxing, Rust
LiveView, or interactive reload) is complete only when all three layers ship
together:

1. an ergonomic public facade on `dreamvm` (or its dedicated public SDK crate);
2. plain-English concept, guide, and reference documentation; and
3. a concise, checked teaching example indexed in `examples/README.md`.

Keep low-level VM plumbing (`RawWord`, low-level `BifEnv` and `BifVal`
internals, raw storage wire records, and timeout-scaling boilerplate)
encapsulated inside `crates/*` rather than leaking it into tutorials or
user-facing examples.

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
  formats, and BEAM tooling remain native compatibility targets.
