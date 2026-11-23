# Roadmap

Status: Current.

This page maps DREAM's milestones. It describes outcomes, not the implementation
queue. Current work lives in [the plan](../process/plan.md), detailed unfinished
work lives in the [focused maintainer plans](../plans/) and
[backlog](../process/backlog.md), and measured performance lives under
[docs/perf](../perf/README.md).

## Current position

Development builds report `0.1.0-dev` on the pre-0.1 public release track (prior
internal construction milestones are archived below and in `CHANGELOG.md`). The
release cut removes the `-dev` suffix when tagged.

DREAM remains pre-1.0. BEAM compatibility is a standing requirement rather
than a milestone that can later be relaxed: code compiled for the pinned OTP
release should observe OTP behavior unless a DREAM extension is explicitly
additive. Differential tests and the recurring compatibility sweeps enforce
that contract.

## Historical internal milestones

| Internal milestone | Outcome |
| --- | --- |
| Internal m1 | Loader, IR, interpreter, and enough BIFs to run factorial end to end. |
| Internal m2 | BEAM processes, mailboxes, links, monitors, generational GC, and the `#[bif]` macro. |
| Internal m3 | OTP behaviors, ETS, persistent terms, code loading, distribution foundations, and the first native fast paths. |
| Internal m4 | Cranelift JIT, TLS distribution, expanded ETS and hot-code support, and clustered `pg`. |
| Internal m5 | Multi-node Phoenix LiveView acceptance with PubSub and Presence. |
| Internal m6 | OTP-fidelity milestone, compatibility command tree, broader observability and distribution, and an empty known BEAM-shaped parity queue. Performance was reported, not used as a release gate. |
| Internal m7 | Performance and native-code milestone: the type-specializing JIT, multi-scheduler scaling, the curated Rust-native NIF boundary, and the standing OTP 29 compatibility sweep. |

Annotated tags and [CHANGELOG.md](../../CHANGELOG.md) own historical records. The
current user-visible limits are listed in
[known limitations](../reference/known-limitations.md); a milestone summary does not
override those limits.

## Pre-0.1 (`0.1.0-dev`): Rust and BEAM interoperability & sub-1.0x OTP runtime

The active pre-0.1 program makes Rust a supported application-development peer
to Erlang, Elixir, and Gleam over the unified `dreamvm-core-*` micro-core.
ADR 0029 and ADR 0058 own the architecture, and the
[Rust interoperability guides](../reference/rust-sdk/README.md) own the public
contract.

The current program includes:

- a `dreamvm-native` SDK that composes from an external Rust project;
- typed terms, messages, calls, process handles, lifecycle, and native process
  homes that retain ordinary BEAM semantics;
- mixed Rust and BEAM application assembly with explicit runtime content and
  reproducible build inputs;
- embedded operation with runtime ownership, shutdown, and local-VM
  isolation boundaries;
- executable examples and task-oriented documentation for Rust, Erlang, Elixir,
  and Gleam developers;
- expanded test support, differential and property coverage, fuzzing, and
  reliable parallel test execution; and
- inside-out performance closure across `Ring 0` through `Ring 5`.

The milestone is ready when the advertised SDK and workflows compile from
external-shaped projects, mixed Rust/BEAM behavior is covered at real runtime
boundaries, required release prerequisites fail when absent, and the remaining
limitations are narrow and documented. The active priorities are in
[plan.md](../process/plan.md); the complete mutable queue is in
[backlog.md](../process/backlog.md).

## Subsequent pre-1.0 extensions and modularization

Follow-on pre-1.0 waves focus on high-value DREAM capabilities that remain
additive to BEAM compatibility, plus modularization worth completing before the
public API is stabilized. Current candidates include:

- build-time Tier-1/Tier-2 AOT, `.rodata` heap snapshots, and tree-shaking;
- deployment targets such as sandboxed isolates, Wasm plugins, mobile AOT, and
  unikernel appliances;
- modular feature flags, `dream.toml` profiles/targets, and zero-config
  adaptive reduction accounting;
- consolidation of overlapping DREAM and erly ETF and symbol surfaces; and
- deterministic multi-node simulation, inside-the-VM debugging, and hot-reload
  ergonomics.

These enter active work through the plan and backlog with evidence, ownership,
and a testable outcome.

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
the [actor substrate scope](../crates/dreamvm-core-actor.md). That work is separate
from the native-process SDK: Rust services can participate in today's VM
without replacing OTP's BEAM implementations.

Trigger-gated ideas and permanent non-goals are classified in the backlog and
stewardship documents. They should not be inferred from milestone names.
