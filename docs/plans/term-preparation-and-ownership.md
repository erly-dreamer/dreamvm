# Term preparation and ownership follow-ups

Reduce avoidable graph preparation, copying and proof-only ownership machinery
while preserving the sole process heap, Fragment manifests and exact BEAM
semantics. The [OTP performance gap plan](otp-performance-gap-closure.md)
owns workload priority; this page owns the bounded term changes below.
The [backlog](../process/backlog.md) separately owns the resource diagnostic
crash.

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

## Remove unused ownership and separate the audited kernel

| Priority | Current evidence | Change and verification |
| --- | --- | --- |
| High | `src/execution_word/region_set/storage.rs` combines the audited raw kernel with safe continuation clusters and roughly 43,000 lines of tests. Portable-hash state, advancement and transfer are far apart. | Move tests to `storage/tests.rs`, preserving `execution_word::region_set::storage::tests` and adjusting its `include_str!` path. Extract portable hashing into a safe child module with `forbid(unsafe_code)` and existing reexports, then binary-match and source-free builder/session clusters. Keep shared placement DTOs at the seam, one checked reader/writer, and raw detach projection in the audited kernel. Qualify direct-crate, feature and current Miri filters after each move. |

## Binary preparation

| Priority | Current evidence and consumer | Candidate and deciding workload |
| --- | --- | --- |
| High | Resident match floats, signed/little-endian fitting integers and UTF get/skip pass through temporary vectors/BigInts; UTF skip discards a constructed scalar. | Add a checked allocation-free fixed-width reader and scalar extraction; keep arbitrary-width fallback and unchanged cursor on invalid data. Differentially cover signed/endian bounds, 16/32/64-bit floats, UTF get/skip, unaligned input, Unicode rejection and nonfinite floats. |
| High | `src/binary_storage.rs::copy_bits` uses per-bit writes whenever either offset is unaligned. A one-bit accumulator remains unaligned across ordinary append. OTP `erl_bits.c::erts_copy_bits_fwd` instead has shifted-byte loops. | Peel partial boundaries and copy shifted full bytes without out-of-range neighbor reads. Cover all source/destination offsets, empty/short/exact extents, prefix preservation and padding, plus fitting/growing/COW sustained appends at 64 bytes, 4 KiB and 1 MiB. |
| High | Fitting writable append stages a fixed seven-word window in a fresh BuildVec; the COW seed path also creates a temporary Vec for an inline source capped at 64 bytes. | Pass an array through the existing private tail writer, keeping Vec producers on their existing route. Use call-local bounded inline-byte scratch only in the copy branch. Check writer epoch, capacity/refusal order, COW, growth, charge and publication; measure populated append loops and scratch. |
| High | `pin_active_writable_slots` fully opens every cold directory per selected slot. `bounded_map_pairs` and `bitstring_referenced_byte_size` also fully open and replay selected prefixes for small socket maps or single binaries. | Use the existing local published-source opener and source-aware descriptor helpers, retaining exact payload/slot/window checks and ending loans before mutation. Compare sent active writers, three-field sendto addresses and repeated referenced-byte-size queries while independently varying unrelated cold occupancy. Keep full relocation/collection validation and standalone-view refusal precedence. |
| Medium | Root scalar-binary iodata makes an exact `copy_semantic_binary` Vec, then reserves another Vec and copies it again. Cons traversal retains Leave frames, so an empty remaining stack identifies the terminal root-binary case. | Return the existing part only for empty result and empty stack; keep unfinished iolist concatenation unchanged. Compare whole binary versus nested/empty/improper/cyclic iodata, aligned/unaligned values, exact bytes and allocation/refusal behavior. |
| Medium | `RetainedBinaryRange::checked_driver_byte_subrange` allocates another Arc source wrapper for every classic TCP outputv window. Its Source build consumer ignores the range's relative offset. | Share the immutable original source and narrow range coordinates; update `TermBuilder::retained_binary_range` to checked-add the source and relative bit offsets. Preserve independent destination leases, small leased windows, charge/native association and physical diagnostics. Compare mixed 1/8/32/256 outputv leaves, nested offsets, arena runs, trace-on/off, packing and builder refusal. |

## Map, literal and snapshot preparation

| Priority | Current evidence and consumer | Candidate and deciding workload |
| --- | --- | --- |
| High | `PersistentMapStore::external_lease_census` performs complete physical observation. Source/candidate collection traces retain the same immutable Store and repeat the census for each descriptor. | Reuse successful neutral lease totals by Store identity within one preparation, across both traces. Preserve nested physical deduplication, descriptor qualification and per-generation charging. Compare 33/1,024/65,536-entry numeric/binary maps, many shared descriptors, nested versions and minor/full GC; reserve receipt scratch fallibly and never cache failure. |
| High | `direct_copy.rs` checks each graph node against every retained literal origin; Fragment sealing repeats count/selection scans. Unrelated origins multiply per-message work. | Reuse the discovery coordinate index to scan origins once, preserving exact word equality, zero-object skip and first-match order. Measure tiny-graph crossover, independently varying graph/origin counts, alias DAGs and early/late reuse. No durable owner index. |
| Medium | HAMT socket field projection restarts the Store checkpoint or overlay `nth` search for each key ordinal. An absent optional control-map field scans quadratic prefixes. | Carry one existing snapshot cursor through Store and one overlay iteration, preserving first-match order. Compare incrementally updated TTL control maps of 3/32/33/256/1,027 entries in sendmsg/sendmmsg; distinguish reconstructed Flat controls and valid address-map constraints. |
| High | Borrowed owned-import grouping linearly searches prior backings; activated-literal batching linearly searches prior selected roots within each activation. Both ordinary complete snapshots/tuple operands can be large. | For measured large batches add fallibly reserved invocation-local indexes, keeping first-seen source/root order and small-batch path. Independently defer existing-source Fragment clones and duplicate optional HAMT-cohort clones until actual retention. Compare 1/3/32/1,024 roles, independent backings, duplicate roots, large single-activation batches and VM/refusal controls. |
| High | `ResidentEtsHashSnapshotCursor::next` loops through all empty retained fixation anchors in one action, while binary-info End reports zero scan work. Sparse snapshots have the same issue. | Add physical-work budget and Pending/Object/End receipts and propagate through ETS binary-info, application-controller and hash-fold consumers. Preserve frozen order and source retry. Test fully deleted fixed tables, sparse long gaps, reverse scans, yielding and tiny budgets against the bounded slot cursor; an empty shortcut alone is insufficient. |
| Medium | Persistent-term info starts serialization cursors; `PersistentTermWordMeter` ignores BinaryChunk events after each full payload extraction. | Add a narrow default-true content requirement, opting only the meter out after unchanged joined-view/extent checks. Retain BinaryChunks progression, width, capacity and charge. Coordinate Resource observation with the critical backlog bug; diagnostic constructor substitution alone changes work and MagicRef publication. Compare large binaries, mixed graphs, tiny budgets and default serialization. |
| Medium | `SemanticHashScratch::reserve_digests` uses exact growth for every scalar child. A wide tuple key reallocates digest storage once per field during persistent-term lookup. | Change only this scratch reservation to amortized growth; retain budget preflight and actual-capacity accounting. Compare tuple arities 1/32/1,024, nested keys, strict scratch limits and typed refusal. Keep exact final boxes and no-growth reservations elsewhere. |
| High | Receiver forest accounting sums every retained Fragment schedule before and after each append, producing quadratic report visits for many independently backed nested map values. | Retain checked temporary sums of immutable payload/allocation reports; update append, clear, prune/replacement and final transfer, observing current container capacities separately. Compare nested maps with distinct/shared backings, active budgets, transient peaks, overflow, cancellation and scratch cost. |
| High | Store point preflight hashes the value and discards its digest. Binary values already have typed owner/window qualification but every visible bit is read during put and Hybrid detach. | Add a private qualified Binary validation branch, retaining budgeted preparation and exact-hash fallback for other families. Compare persistent-term large values and message detachment, inline/leased/compound controls, graph/manifest errors, source refusal and key routing. |
| Medium | `TermBuildRootMap::from_complete_inventory_ordinals` scans every accepted prefix for duplicate ordinals, including increasing dictionary GetKeys roots. | Track accepted maximum; skip only ordinals above it and keep first-duplicate search otherwise. Preserve range-before-duplicate errors and arbitrary order. Compare increasing/descending/random maps, `[2,1,2]`, out-of-range values, empty maps and dictionary sizes through 1,024. |
| High | Ordered Hybrid semantic schedules binary-search an insertion and synchronously rotate the entire completed prefix. Distinct same-size map comparisons accumulate quadratic entry moves. | Use a bounded stable merge continuation with fallibly admitted scratch and resumable comparisons/copy phases. Preserve key/value roles, version requalification, cancellation, collection refresh and charges. Compare 33/256/1,024/4,096 associations, mostly-base/all-overlay, compound keys, equal/late-unequal values and small-map scratch crossover. |
| High | One-value GetMapElements selection reserves a one-slot matches Vec even though total must equal one; routed HAMT selection never uses the buffer. | Store private match metadata in Option in live/inert state, preserving zero/one invariants and supplied index bounds. Keep escaping values Vec, pins/imports and completion distinctions. Measure dormant workspace size and compound-value map selections with capacity, transfer and refusal controls. |
| High | Incremental decoded map key census initializes seen arrays across the whole growing builder prefix for each map. Synchronous `TermBuilder::canonical_map` has the same repeated prefix census. | Share lazily retained builder mark/touched-index scratch across maps, resetting only touched indexes on success/refusal. Carry it through partial custody and retire before the sealed plan. Preserve old logical initialization charges with bounded arithmetic progress; do not remove reduction charges. Compare sibling singleton maps, deep/shared keys, empty maps, partial transfer and scratch-budget refusal. |
| High | Replacement start-bit initialization restarts source-plan scans for every imported/generated word. Complete persistent-term float-tuple snapshots force this path and add quadratic concatenation bookkeeping. | Stream source direct-start slices chained with generated starts through the existing monotonic packed writer. Preserve source-prefix/vacant branches, exhaustion errors and fault ordinals. Compare many independent float-tuple sources, empty plans, literal reuse, multi-byte packed boundaries and cancellation. |
| High | Portable-hash `semantic_root_ordinal` sums all prior map-frame root lengths. Collect-before-child traversal clears those vectors before later map children request roots. | Remove the always-zero prefix fold only after proving that invariant across resume/collection/transfer. Keep frame/pending-role validation and checked descendant arithmetic; add debug evidence if useful. Compare many nested/peer Hybrid maps, missing-root capacity, tiny slices and detached/Flat controls. |
| Medium | Fitting bignum installation allocates/copies another normalized limb Box. The ordinary moving builder likewise copies a plan it exclusively consumes. | Stage an explicit pending bignum node index in the existing record slot; move its original Box only after every fitting preflight succeeds. Moving installation can take limbs directly at its existing write boundary. Avoid an auxiliary pending vector or invalid empty descriptor. Cover capacity/refusal retry, sign/high-limb laws, aliases, rollback and large limbs. |
| Medium | Moving generated and fused-import builds allocate/fill binary, Resource and MagicRef payload tables sized for all nodes, even absent these families. | Iterate node indices and take each family's existing Option at its typed write boundary; delete auxiliary tables. Keep complete presence validation, plan contained guards, draft rollback and descriptor order. Compare scalar/compound/mixed builds, payload refusal/cancellation and final owner retirement. |
| Medium | Collection copies rewritten roots into a second exact buffer even for full/hibernate collection with no old-root suffix. | Move the existing exact box when its length equals supplied roots, retaining prefix copy for an actual minor suffix. Preserve candidate closure/binary validation, rewrite/fault receipts and BeforeSwap. Compare full/hibernate/minor with and without old roots, large inventories and refusal. |
| High | Store snapshot Association always replaces the resident owner per pair; the existing inline append branch supports only a single root cons. Merge/map_next can repeatedly copy unrelated retained heap and the growing list. | Extend the checked inline-only tail to five-word tuple-plus-cons associations under the same writer and baseline. Keep complete-root admission, checkpoint/direction, exact charges and replacement on capacity/noninline/fault misses. Compare populated maps:merge/map_next, mixed pairs, append refusal and retained heap sizes. |
| Medium | Shortest-float midpoint checking constructs BigInts for ordinary nonties with odd final digits. | Reject when the existing mantissa's two-adic valuation cannot equal the decimal exponent; retain exact BigInt equality fallback. Differentially cover finite extremes/subnormals, real midpoint ties, signs/negative zero, all formatting options and option errors; compare representative BIF conversions and scratch. |
| Medium | Comparison/snapshot map preflight clones full Weak version receipts for Base and already-bound Overlay selections; candidate preflight also creates an unused need after binding. | Clone only in real missing-root branches after unchanged qualification. Candidate construction needs the existing pending/missing-root guard; retain actual pending receipt clones. Compare distinct mostly-base/mixed/all-overlay maps, compound-key updates and received/local phash2, with collection, pending validation and capacity retry. |
