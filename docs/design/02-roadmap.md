# Roadmap

This page maps DREAM's milestones. It describes outcomes, not the implementation
queue. Current work lives in [the plan](../process/plan.md), detailed unfinished
work lives in the [focused maintainer plans](../plans/) and
[backlog](../process/backlog.md), and measured performance lives under
[docs/perf](../perf/README.md).

## Current position

`v0.7.0` is the latest tagged internal milestone. v0.8 is the current target,
and development builds report `0.8.0-dev`. The release cut removes the `-dev`
suffix and tags the same version.

DREAM remains pre-1.0. BEAM compatibility is a standing requirement rather
than a milestone that can later be relaxed: code compiled for the pinned OTP
release should observe OTP behavior unless a DREAM extension is explicitly
additive. Differential tests and the recurring compatibility sweeps enforce
that contract.

## Shipped milestones

| Milestone | Outcome |
| --- | --- |
| v0.1 | Loader, IR, interpreter, and enough BIFs to run factorial end to end. |
| v0.2 | BEAM processes, mailboxes, links, monitors, generational GC, and the `#[bif]` macro. |
| v0.3 | OTP behaviors, ETS, persistent terms, code loading, distribution foundations, and the first native fast paths. |
| v0.4 | Cranelift JIT, TLS distribution, stronger ETS and hot-code support, and clustered `pg`. |
| v0.5 | Multi-node Phoenix LiveView acceptance with PubSub and Presence. |
| v0.6 | OTP-fidelity milestone, compatibility command tree, broader observability and distribution, and an empty known BEAM-shaped parity queue. Performance was reported rather than used as the tag gate. |
| v0.7 | Performance and native-code milestone: the type-specializing JIT, multi-scheduler scaling, the curated Rust-native NIF boundary, and the standing OTP 29 compatibility sweep. Attributed performance residuals continue in later work. |

Annotated tags and [CHANGELOG.md](../../CHANGELOG.md) own release history. The
current user-visible limits are listed in
[known limitations](../known-limitations.md); a milestone summary does not
override those limits.

## v0.8: Rust and BEAM interoperability

v0.8 makes Rust a supported application-development peer to Erlang and Elixir.
ADR 0029 owns the architecture, and the
[Rust interoperability guides](../rust-interop/README.md) own the public
contract.

The current program includes:

- a coherent `dreamvm-native` SDK that composes from an external Rust project;
- typed terms, messages, calls, process handles, lifecycle, and native process
  homes that retain ordinary BEAM semantics;
- mixed Rust and BEAM application assembly with explicit runtime content and
  reproducible build inputs;
- embedded operation with clear runtime ownership, shutdown, and local-VM
  isolation boundaries;
- executable examples and task-oriented documentation for Rust, Erlang, and
  Elixir developers;
- stronger test support, differential and property coverage, fuzzing, and
  reliable parallel test execution; and
- continued work on the attributed performance residuals carried by the v0.7
  tag.

The milestone is ready when the advertised SDK and workflows compile from
external-shaped projects, mixed Rust/BEAM behavior is covered at real runtime
boundaries, required release prerequisites fail when absent, and the remaining
limitations are narrow and documented. The active priorities are in
[plan.md](../process/plan.md); the complete mutable queue is in
[backlog.md](../process/backlog.md).

## v0.9: extensions and pre-1.0 polish

v0.9 is reserved for high-value DREAM extensions that remain additive to BEAM
compatibility, plus structural work worth completing before the public API is
stabilized. Current candidates include:

- build-time AOT and faster startup paths;
- deployment experiments such as WASM, embedded, or unikernel targets;
- scheduler, environment, and controller crate decomposition;
- consolidation of overlapping DREAM and erly ETF surfaces; and
- completion of performance work that remains after v0.8.

These are directions, not promises that every candidate ships in v0.9. An item
enters active work through the plan and backlog with evidence, ownership, and a
testable outcome.

## 1.0: stability commitment

ADR 0007 owns the 1.0 trigger and sweep. In addition to the shipped runtime
milestones, DREAM needs an external production consumer or representative
production-shaped workload and a sustained period without major API
restructuring. The 1.0 pass reviews every public function, type, module, error
surface, and supported OTP range before semantic-versioning guarantees begin.

Until then, pre-1.0 APIs may be corrected without compatibility shims or
deprecation cycles. BEAM-observable behavior remains compatibility-sensitive
throughout.

## Longer-term direction

The post-1.0 north star is convergence between DREAM's VM substrate and erly's
OTP service hosts through `dreamvm-node-substrate`. The durable boundary is
described in [the erly stewardship guide](../stewardship/erly-boundary.md) and
the [crate scope](../crates/dreamvm-node-substrate.md). That work is separate
from the v0.8 native-process SDK: Rust services can participate in today's VM
without replacing OTP's BEAM implementations.

Trigger-gated ideas and permanent non-goals are classified in the backlog and
stewardship documents. They should not be inferred from milestone names.
