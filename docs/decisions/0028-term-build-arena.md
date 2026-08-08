# 0028: Pool boxed-term allocations before changing their representation

Status: Accepted (narrowed by ADR 0041)

Date: 2026-07-11

Related decisions: ADR 0009 (feature-gated unsafe performance work), ADR 0013
(narrow `Term`), ADR 0021 (necessary native dependencies), and ADR 0023 (v0.7
performance goals).

## ADR 0041 narrowing

The allocator selection remains in force: the CLI defaults to jemalloc,
mimalloc remains opt-in, and embedding applications retain allocator control.
ADR 0041 supersedes this document's deferral of flat process objects behind the
old boxed-allocation revisit triggers. Owning execution values, stable-box
ledgers, graph-shaped detachment, public roots, generated-code projection, and
fixed cons slabs now form one measured structural ceiling.

The replacement flat-region allocator and compacting collector still require
fresh ADR 0009 evidence before becoming the default. The earlier allocator
probe does not authorize their unsafe implementation and does not prevent the
interpreter-only safe-backend vertical that establishes the new ownership
contract.

## Context

DREAM allocates each boxed term as a separate Rust heap object. In the normal
arena-enabled runtime, process-local boxes use `Rc` backing and detached boxes
use atomic `Arc` backing. OTP instead stores many boxed shapes as flat word
arrays on a process heap.

Profiles of JSON decoding, `gen_server` calls, message copying, and crypto
outputs all found meaningful work in boxed allocation and cleanup. There were
two plausible responses:

- retain the current term representation and use a pooling allocator; or
- represent suitable boxed values in the process arena, then teach the
  collector to trace and relocate them.

The second option can remove more overhead and may use less resident memory,
but it changes the term representation, collector, cross-process copy path, and
detached ownership boundary together.

## Decision

Use jemalloc as the default allocator for the `dreamvm` CLI. Keep mimalloc as an
opt-in choice for compile-heavy workloads. Defer bump-allocated boxed terms
until current measurements satisfy a defined revisit trigger.

The allocator decision is implemented by the `alloc-jemalloc` default feature
in `dreamvm-cli`. Applications that embed DREAM as a library retain control of
their process allocator.

The future representation is documented in
[`term-build-arena.md`](../design/term/term-build-arena.md). It is a design kept for
a measured need, not scheduled release work.

## Rationale

The isolated probe measured the existing boxed build at 3.11 times the
instruction count of an OTP-style bump-allocation floor. A pooling allocator
captured about 86 percent of the removable cost in that probe. A real JSON
encode/decode workload improved by about 17 percent in the initial comparison.

The final allocator battery found improvements of 22 percent for JSON term
churn, 9 percent for ETF, and 8 percent for timers, with no material resident
memory increase for jemalloc. Mimalloc performed better on some compile-heavy
workloads but used more resident memory. The full results and method are in
[`jemalloc-decision-2026-07-11.md`](../perf/runs/jemalloc-decision-2026-07-11.md).

After pooling, the estimated remaining representation overhead was too small to
justify an unsafe collector and term-layout change. This choice preserves the
larger measured gain while keeping the more invasive option available if the
workload changes.

## Revisit triggers

Reconsider bump-allocated boxed terms when at least one of these conditions is
demonstrated on the current implementation:

- Boxed allocation remains large enough after pooling to clear ADR 0009's
  performance threshold on a real workload.
- A supported deployment has a measured resident-memory problem caused by the
  pooling allocator, and bump allocation improves it.
- A new boxed-build-heavy workload materially changes the expected benefit.

The old probe is not sufficient by itself. Re-profile before changing the term
representation.

## Consequences

- The CLI pays for a native allocator dependency and its platform support
  obligations. ADR 0021 governs that dependency.
- Library consumers can continue choosing the allocator appropriate for their
  host application.
- The current boxed representation and collector remain simpler than the
  proposed arena design.
- Some per-object reference-counting, layout, and cleanup cost remains.
- Binary payload adoption and duplicate term construction remain independent
  optimizations; they do not need to wait for an arena representation.

## Evidence

- [Term arena probes](../perf/runs/term-arena-probes-2026-07-11.md)
- [Jemalloc decision battery](../perf/runs/jemalloc-decision-2026-07-11.md)
