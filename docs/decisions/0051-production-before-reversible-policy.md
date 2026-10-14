# 0051: Put production authority before reversible policy

Status: Accepted (sequencing amended by ADR 0058)
Date: 2026-08-11

Amends: ADR 0048 (direct runtime authority cutovers).

Clarifies: ADR 0009 (unsafe performance paths), ADR 0043 (joined process
authority sequencing), and ADR 0049 (the B5 foundation and optional Slice
5c).

Relates to: ADR 0041 (term ownership), ADR 0043 (process authority), ADR 0050
(native code authority), the
[runtime architecture ceiling-removal
plan](../plans/runtime-architecture-ceiling-removal.md), and the
[runtime architecture continuation
plan](../plans/runtime-architecture-continuation.md).

Planning amendment: [ADR 0058](0058-deliver-interop-and-performance-together.md)
replaces the blanket post-checkpoint policy ordering. Measured heap, mailbox,
and operation-interface work may accompany the next interop consumer before
broad native execution closes. Complete authority, safety, resource, and
behavior proof remains required at the boundary actually replaced.

## Context

The direct-cutover program resolved many logical and physical questions before
opening their production authorities. That work prevented real ownership and
lifecycle errors, but it also let reversible policy questions grow into
prerequisites. More evidence could always refine layout, growth, placement,
batching, attachment, or engine policy. Waiting for every such refinement
delays the integration that reveals which boundaries are actually coupled.

Pre-1.0 source history already provides cheap rollback. A simple safe
implementation that closes one authority is therefore more valuable than a
locally optimal inactive model, provided it meets correctness, compatibility,
resource, and deletion gates.

The external ResidentStore and ArrivalIngress studies remain accepted inputs
to their recorded physical choices. They also showed that an external harness
for an internal ownership protocol costs more to reproduce and cannot exercise
private production types directly. Their limitations must not become a reason
to repeat that workflow.

## Decision

### Production work precedes reversible policy

Once a safe selected authority can replace one complete producer, consumer,
and lifecycle boundary, the next slice performs that production cut and
deletes the replaced authority. An inactive precursor is justified only when
it is a necessary dependency of a named near-term cutover. Independent
interest, possible future reuse, or an opportunity to refine an already
conforming physical choice is not enough.

Correctness and authority closure remain core work. This includes sole
ownership, complete holder coverage, lifecycle and failure atomicity, exact
generation checks, BEAM-visible behavior, hard resource bounds, and deletion
of the replaced bridge. These obligations cannot be renamed as continuation
policy.

Reversible layout, packing, growth, placement, batching, integration
thresholds, optional attachment, and physical engine or call-convention policy
move to the continuation plan when the simplest safe production
implementation satisfies the core gates. The core term cut therefore uses a
safe production collector and heap-copy-only Fragment installation. Optional
Slice 5c attachment, collector-policy competition, and a replacement unsafe
collector require later measured triggers. They do not gate the safe cut.

An existing adjacent authority may remain the sole authority until its own
direct replacement. It may not gain a second mutable owner or a selector
between old and new. Integration is the preferred way to discover another
boundary that really must join the cut. A speculative model alone is not
evidence that every adjacent authority is inseparable.

For C3, the resident store, one membership union, attachments, run lease, and
owner-granted movement may cut over while the current `InboxProducer` remains
the sole cross-owner ingress. Every resident-side fold and mutation must then
run under `RunLease`, and the existing routed wake remains only a prompt. A
later direct cut replaces `InboxProducer` and that prompt with the selected
`ArrivalIngress`; replacing ingress alone before its lease-owned consumer is
still forbidden.

### Tournaments answer one unresolved decision

A tournament opens only when at least two conforming choices remain and its
result changes a named representation, default, unsafe admission, or
production-policy decision. Its governing ADR names the question,
reachability, measurement, bounded budget, stop condition, evidence, and deletion
result. A tournament does not reconfirm a selected architecture, collect
interesting numbers, or postpone a production cut.

The experiment lives in the crate that owns the authority. Its surface is
private, its direct-crate feature or configuration is default off, and it has
no facade forwarding, public API, production consumer, selector, or durable
compatibility path. A coherent experiment-branch revision is committed before
the first decision-bearing measurement. This provenance commit does not open
or merge an unsafe production path before ADR 0009's evidence gate.

An external source harness is reserved for an inherently external question,
such as OS, process, RSS, toolchain, third-party consumer, or cross-runtime
behavior that the owning crate cannot reproduce faithfully. Internal
ownership, lifecycle, layout, and concurrency candidates belong in the owning
crate even when the rejected source will later be deleted.

After a decision, rejected candidates, selectors, tournament features, and
candidate-shaped facades are deleted before production opens. Git history and
concise evidence preserve the implementation without charging it to the
maintained runtime. The frozen source revision joins durable repository history
with the reviewed evidence, and a later commit deletes rejected code. For an
unsafe candidate this happens only after its measurement gate, so the
premeasurement branch commit does not violate ADR 0009's landing rule.

### The new evidence discipline is prospective

Accepted evidence recorded before this decision remains historical selection
input and does not need to be rerun solely because its harness was external or
its source was archived after measurement. It grants no production proof
beyond the limitations already recorded, and it is not precedent for another
external internal-authority experiment.

Every new decision-bearing run follows this decision and
`docs/stewardship/performance.md`.
Its controlling source is frozen in Git before measurement, while results land
afterward. A source change starts a new measurement boundary.

## Consequences

- Production diffs and deletion of duplicate authority take priority over
  further refinement of a conforming safe design.
- The core checkpoint becomes smaller without weakening its ownership,
  lifecycle, BEAM, density, or failure obligations.
- Continuation work starts from integrated measurements, so later policy
  experiments target costs that survived the real cutover.
- Direct-crate experiments can use private types and tests with less replay and
  provenance machinery than external copies.
- Some first production implementations are deliberately conservative. Their
  reversible policy debt is named in the continuation plan rather than hidden
  in a growing core gate.
