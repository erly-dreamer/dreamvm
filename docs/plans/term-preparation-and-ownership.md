# Term preparation and ownership follow-ups

Reduce avoidable term preparation, copying and scratch while preserving the
sole process heap, Fragment manifests and exact BEAM semantics. The
[OTP performance gap plan](otp-performance-gap-closure.md) owns workload priority
and measured acceptance; this page retains its term-level optimization
candidates. These remain independently owned performance work, not prerequisites
for further interoperability implementation.

The costs below are verified source mechanisms, not measured product gains.
Code paths are relative to `crates/dreamvm-term/` unless another crate is named.
Remove an entry after its implementation and evidence are accepted. Source
history retains removed experiments and proof implementations.

## Implementation and acceptance

Work one named decision at a time under ADR 0051. A measured candidate lives
privately in the owning crate behind a direct default-off feature or test
configuration, on a coherent experiment branch before measurement. Keep one
runtime owner and writer; do not introduce an alternate production authority.

A borrowed serialization traversal must preserve the original codec's semantic
charges and bounded continuation before becoming a production consumer. An
immutable graph loan qualifies lifetime, not scheduling or allocation refusal.

For a candidate that adds a branch, index, cache, algorithm or scratch layout,
compare matched release builds with the same features. Start with A/A, then
at least seven interleaved A/B repetitions pinned to the same CPUs. Report
median instructions, cycles and CPU time, together with allocation counts and
retained/peak scratch where relevant. Include realistic populated owners,
small inputs and the unaffected path; shared-state changes also need threaded
workloads. Keep a faster candidate, or an equal candidate with clearer code;
delete a loser and put measured current-baseline evidence in the performance
rejection ledger. The stop condition is a regression in semantics, custody,
refusal, resources, scheduler fairness or measured cost that does not pay for
the added complexity. Pure deletions of redundant work need no invented
speedup claim.

Retain source and result order, VM/publication/generation qualification,
fallible capacity, cancellation and final retirement. Preserve existing
logical work and reduction receipts independently of physical work savings.
Add failing direct-crate tests for bugs; use real BEAM fixtures and the pinned
OTP differential for observable behavior. Check affected crate tests and API
consumers, with a fresh review of each coherent implementation chunk.
Documentation is maintainer-only for private algorithms; update public
rustdoc, guides or references if an accepted change alters a user contract.

## Map, literal and snapshot preparation

The joined map/literal candidate now has Direct, Area and Store/Hybrid
readers through one rooted schedule, including Store-backed
`RegionSetTermRef::visit_map_entries`. Remaining semantic/accounting consumers
belong to the [performance plan](otp-performance-gap-closure.md#remaining-data-operation-work).
The source-level optimization candidates below remain separate from that work.

| Priority | Current evidence and consumer | Candidate and deciding workload |
| --- | --- | --- |
| Medium | Comparison/snapshot map preflight clones full Weak version receipts for Base and already-bound Overlay selections; candidate preflight also creates an unused need after binding. | Clone only in real missing-root branches after unchanged qualification. Candidate construction needs the existing pending/missing-root guard; retain actual pending receipt clones. Compare distinct mostly-base/mixed/all-overlay maps, compound-key updates and received/local phash2, with collection, pending validation and capacity retry. |
