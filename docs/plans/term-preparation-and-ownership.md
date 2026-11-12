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

## Incoming owned binary tails

Off-VM calls build their source-free recipe in private scratch and publish an
owned message. Their receiver enters `owner_fragment.rs` with
`ExportSelectedRoots`, rather than the incoming graph-plan installer. Binary
messages currently replace the receiver because the existing direct append
supports a narrower set of cold records. Minor collection leaves vacant
slots, so a long-lived owner can repeatedly copy an expanding directory.

Complete the existing `DirectGraphAppend` consumer for qualified binary plans
before claiming this cost removed. Its current record layout and preparation
helpers omit leased binaries; the direct word writer accepts only inline
binary inputs. Preserve one canonical window writer, remap actual reused
cold slots and generations, initialize shared carriers once, and retain
borrowed-literal policy. The append commit must precompute exact new binary
credit with overflow refusal, rather than return its current zero-credit scan.
Keep original occurrence expansion, writable exclusions, literal claims,
reference-observer timing, fault points and Fragment-seat admission before
publication. Compare cold-directory length over repeated Minor collections,
full binary contents, ordinary control traffic, C8 service costs and sustained
RSS. Directory compaction and peak backing reclamation remain distinct sizing
choices; forcing Full alone does not promise physical memory shrink.

The [native boundary comparison](../perf/runs/native-binary-and-sibling-send-2026-11-12.md)
records the measured current cost. Changing the separate incoming graph guard
does not reach this owned call path and is not evidence of its recovery.

## Map, literal and snapshot preparation

The joined map/literal candidate now has Direct, Area and Store/Hybrid
readers through one rooted schedule, including Store-backed
`RegionSetTermRef::visit_map_entries`. Remaining semantic/accounting consumers
belong to the [performance plan](otp-performance-gap-closure.md#remaining-data-operation-work).
The source-level optimization candidates below remain separate from that work.

| Priority | Current evidence and consumer | Candidate and deciding workload |
| --- | --- | --- |
| Medium | Persistent-term info uses MemoryMeasurement cursors that still construct joined binary views and walk BinaryChunk events whose payload bits the word meter ignores. | Add a narrow default-true content requirement, opting only the meter out after unchanged joined-view/extent checks. Retain BinaryChunks progression, width, capacity and charge. Preserve the current Resource observation, raw-file handle lifetime and absence of MagicRef publication. Compare large binaries, mixed graphs, tiny budgets and default serialization. |
| Medium | `SemanticHashScratch::reserve_digests` uses exact growth for every scalar child. A wide tuple key reallocates digest storage once per field during persistent-term lookup. | Change only this scratch reservation to amortized growth; retain budget preflight and actual-capacity accounting. Compare tuple arities 1/32/1,024, nested keys, strict scratch limits and typed refusal. Keep exact final boxes and no-growth reservations elsewhere. |
| Medium | `TermBuildRootMap::from_complete_inventory_ordinals` scans every accepted prefix for duplicate ordinals, including increasing dictionary GetKeys roots. | Track accepted maximum; skip only ordinals above it and keep first-duplicate search otherwise. Preserve range-before-duplicate errors and arbitrary order. Compare increasing/descending/random maps, `[2,1,2]`, out-of-range values, empty maps and dictionary sizes through 1,024. |
| Medium | Shortest-float midpoint checking constructs BigInts for ordinary nonties with odd final digits. | Reject when the existing mantissa's two-adic valuation cannot equal the decimal exponent; retain exact BigInt equality fallback. Differentially cover finite extremes/subnormals, real midpoint ties, signs/negative zero, all formatting options and option errors; compare representative BIF conversions and scratch. |
| Medium | Comparison/snapshot map preflight clones full Weak version receipts for Base and already-bound Overlay selections; candidate preflight also creates an unused need after binding. | Clone only in real missing-root branches after unchanged qualification. Candidate construction needs the existing pending/missing-root guard; retain actual pending receipt clones. Compare distinct mostly-base/mixed/all-overlay maps, compound-key updates and received/local phash2, with collection, pending validation and capacity retry. |
