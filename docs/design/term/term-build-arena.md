# Term construction and allocation

Status: Current planning input for C1 storage. No new physical representation
is selected here.

## Outcome

Construction should cost the new value and the resources it actually needs,
without repeatedly copying unrelated live storage. Process-owned ExecutionWord
storage and canonical immutable Fragment values keep their explicit ownership,
root, and Rust-boundary contracts.

The old proposal to replace individually owning boxed terms with an arena is
superseded by C1. Current production already has flat list/tuple words and typed
cold family payloads under B5 RegionSetOwner. Do not restore the removed owning
Term or introduce a second arena runtime to pursue that old proposal.

The [term ownership contract](term-heap-kernel-migration.md) owns access,
construction, roots, refusal, and retirement. The
[operation-cost design](../runtime-operation-costs.md) orders current work;
[remaining term families](../../plans/runtime-architecture-continuation.md#remaining-term-family-representation-work)
keeps compact family candidates explicit.

## Questions worth measuring

- Which construction resource misses: direct words, cold slots, typed-record
  bytes, or a supported shape?
- Can the fitting writer and existing storage serve the operation without
  repeating planning, allocating snapshots, or moving the whole owner?
- Can minor collection preserve old storage rather than copying it again?
- Does a compact family form remove actual allocation or projection cost?
- Would retained immutable message backing remove a copy, and what large
  backing can an escaped small subterm retain?

Use ETF, parser, compiler, or message consumers according to the actual cost.
Start with a bounded baseline/candidate probe and output agreement. A layout
change expands validation to complete constructors, scanning, aliases, moving
GC, failure, accounting, final-owner release, and the affected Rust boundary.
Measure CPU, useful throughput, pauses, and peak/retained memory; allocation
count alone does not establish an improvement.

Allocator pooling and provenance observation have their own decisions. The
[earlier allocator probes](../../perf/runs/term-arena-probes-2026-07-11.md)
explain that historical choice, not current C1 costs.
[ADR 0052](../../decisions/0052-observe-vm-allocation-origins.md) owns current
allocation-origin observation. A changed raw representation or unsafe algorithm
needs its own scoped safety evidence. There is no standing unsafe arena
permission in this page.
