# Compact RegionSet storage-kernel tournament

Status: historical tournament and B4 evidence retained; B5 selected by ADR
0049; no process storage change

ADR 0049 supersedes this packet's selection posture. B5 is now the sole
selected 64-bit production representation, while the measurements and safe
oracle below remain historical decision evidence. The production train does
not extend this tournament in place: it implements B5 in
`execution_word/region_set/storage.rs`, closes the durable-owner matrix, and
deletes B4, the feature, selectors, report and session types, hot ledger,
quarantine, attachment-initialization evidence, and fault scaffolding before
the direct heap-only 5b switch.

Production 5b adds a third neutral nonwrapping
`DescriptorSlotGeneration` beside owner generation and scope epoch. It
qualifies one complete cold descriptor payload and every reference to it,
without `RegionAttachment`, attachment publication, or a receipt. Any
attachment-initialization or receipt language below is historical 5c candidate
evidence only.

## Outcome

At the time of this tournament, no production `RegionSetOwner` storage kernel
was selected. ADR 0049 subsequently selects B5. The historical tournament
closed the safe-design search and narrowed review to two mechanically
different allocation organizations under one authority mechanism:

- A1 keeps the existing 24-byte `PublicationTargetMarker`, including its exact
  weak term-domain identity and distinct full-width owner-generation and
  scope-epoch clocks. A higher-ranked callback lends the owner and prevents
  authority from escaping. It is the retained authority mechanism.
- B4 places that marker and one thin backing pointer in a separate 32-byte
  owner core. It is the retained control. An inhabited owner has one owner
  allocation plus one unified backing allocation.
- B5 begins one allocation with the same 32-byte marker and layout header,
  then co-locates a checked descriptor, young words and start metadata, old
  words and start metadata, and cold slots. It was the retained leading
  hypothesis and ADR 0049 subsequently selected it. An inhabited owner still
  has one allocation.

Both backing candidates required allocation-layout and provenance operations
that safe Rust cannot supply. The default migration packet still contains
only safe checked layout planning, paired exact-start observations, and
semantic transaction tests. The separate, direct
`unsafe-region-set-storage-tournament` feature now implements the first B4
evidence lifetime in one audited raw module. It creates no production
constructor and changes no process, heap, collector, mailbox, or publication
path. At packet close, B5 was not implemented.

Machine-readable candidate reports use four evidence states. `Proved` means
concrete code in this packet or an existing authority path mechanically
establishes a property. `Projected` means the design is expected to supply it
but no candidate implementation does. `Unproven` marks a mandatory admission
obligation. `Disproved` records a known structural failure. Retention and
evidence are independent: a retained leader may still have unproven fields.

Within the historical candidate report, `RetainedLeader` is deliberately not
`Selected`. ADR 0049 later supplies the policy selection. B5 still cannot
become production storage until its pointer provenance, checked construction
and deallocation, stopped relocation, address independence, typed allocation
failure, exact-start and shape validation, independent region growth, Miri,
property, fault, and representative benchmark evidence all pass.

## Mandatory joined properties

The tournament applies every property together. Passing only the 32-byte core
or the one-allocation count is insufficient.

| Property | Required result |
| --- | --- |
| Process holder | One eight-byte handle |
| Empty owner | At most 40 requested out-of-line bytes, one allocation, zero direct and cold backing |
| Inhabited placement | At most one structural placement allocation |
| Projection | Direct depth at most two, cold-slot depth at most three, zero direct-path `Arc` operations |
| Authority | Exact VM and term domain, separate nonzero nonwrapping owner, scope, and slot-generation clocks |
| Scope | Fresh nonescaping authority tied to the exact owner or run borrow |
| Direct objects | Arbitrary contiguous size, stable address except during an explicit stopped relocation |
| Relocation | Allocate, rewrite exact roots and interiors while old storage lives, swap, then retire old storage |
| Index | Constant-time exact-start and boxed-or-cons shape validation |
| Regions | Independent young and old logical growth plus lazy cold storage |
| Failure | Typed failure before publication with exact conservation |
| Density | Checked requested and allocator-observed ledgers at 10,000 and 100,000 processes |

No global registry, scheduler side table, raw domain pointer, coincident clock
values, fixed object ceiling, unbounded chunk walk, or huge virtual reservation
may substitute for one of these properties.

## Authority tournament

The code derives the marker sizes from the actual types and reports the
properties separately.

| ID | Mechanism | Marker bytes | Exact domain | Nonescaping owner borrow | Safe | Disposition |
| --- | --- | ---: | --- | --- | --- | --- |
| A1 | Full marker plus higher-ranked callback | 24 | proved | proved | proved | retained leader |
| A2 | Full marker plus owner-borrowing RAII scope | 24 | projected | projected | projected | retained control |
| A3 | Generation and epoch plus generative brand | 16 | disproved | projected | projected | rejected |
| A4 | Generation and epoch by construction convention | 16 | disproved | disproved | projected | rejected |

A1 mechanically preserves the exact weak-domain identity and has the smaller
misuse surface because the existing higher-ranked callback cannot return the
owner or an owner-borrowing projection. A2 remains a hypothetical control for
a future ergonomic scope API. Reusing the full marker projects the same domain
and clock behavior, but no RAII implementation or nonescape proof exists in
this packet. A3 can project a fresh lexical brand but cannot safely bind a
long-lived resident owner to the exact term-domain allocation across separate
callbacks. A4 fails closed-domain rejection outright. Neither clock
coincidence nor a scheduler convention is domain identity.

The authority result therefore retains A1. It does not change the current
proof callback or grant a production mint.

## Backing tournament

| ID | Organization | Full-marker core | Typed fallible growth | Stable direct address | Arbitrary contiguous object | Historical packet result |
| --- | --- | ---: | --- | --- | --- | --- |
| B1 | Standard `Vec`, boxed slice, or `SmallVec` owners | at least 96 bytes for three `Vec` owners | yes for `Vec` reserve | no across implicit growth | yes | reject layout, depth, and relocation |
| B2 | Third-party thin vectors | 48 bytes for three handles | no | no across implicit reallocation | yes | reject fallibility, stability, local audit, and core size |
| B3 | Three local one-word owners | 48 bytes | unproven | unproven | projected | reject joined 40-byte core bound |
| B4 | Full marker plus separate unified backing | 32 bytes | proved by the first raw evidence packet | proved between stopped relocations | projected beyond the exercised semantic envelope | retained control |
| B5 | Full marker coallocated with all sections | 32-byte empty header | unproven | unproven | projected by checked layout only | retained leader, not selected in this packet |
| B6 | Fixed or chained segmented backing | shape dependent | yes | only within blocks | no arbitrary contiguous object or bounded chain lookup | reject |
| B7 | Huge virtual reservation | shape dependent | OS dependent | yes | yes | reject density, portability, and independent policy |

B2 and B3 do not become compliant by calling their storage backing rather than
representation. The full marker plus three pointers is 48 bytes before any
backing. B4 and B5 instead need only one backing organization and retain the
full marker in 32 bytes.

For B5, the report still marks only zero empty requested backing and
independent logical descriptor geometry as proved. The B4 report additionally
marks typed fallible growth, stable direct projection between stopped
relocations, bounded projection depth, and locally auditable ownership as
proved when the evidence feature is selected. Arbitrary contiguous storage
beyond the exercised semantic envelope and lazy physical cold allocation stay
projected. Independent physical growth is disproved for both unified
organizations: growing any section requires a stopped relocation of the
combined backing. The contract requires independent logical young and old
semantics, not a false claim that their bytes grow independently.

## Checked B4 and B5 layouts

The feature-gated planner uses `std::alloc::Layout` without allocating. It
checks logical length against capacity, the frozen direct-space word-count and
cold-slot coordinate domains, packed-index arithmetic, every section
extension, final padding, and the platform allocation-layout limit. Its
in-allocation descriptor contains independent young, old, and cold lengths and
capacities. Reconstructing from those retained descriptor values must produce
the same storage size and alignment used for eventual deallocation.

Young and old length and capacity accept exactly
`MAX_PROCESS_HEAP_WORDS` and reject the next value. Cold length and capacity
accept exactly `MAX_EXECUTION_EXTERNAL_OWNER_SLOT` and reject the next value.
These are semantic checks even when Rust `Layout` could represent the larger
request. Boundary tests plan layouts only and allocate no huge backing.

Both empty candidates request one 32-byte owner allocation and no backing.
Including the eight-byte `ProcessHeap` handle, the kernel requests 40 bytes per
empty process:

| Density | Kernel handle plus empty owner |
| --- | ---: |
| One process | 40 bytes |
| 10,000 processes | 400,000 bytes |
| 100,000 processes | 4,000,000 bytes |

Replacing the current 112-byte safe `ProcessHeap` with the 72-byte
policy-plus-handle model and adding the separate 32-byte owner allocation gives
816 requested bytes per empty process, 8,160,000 bytes at 10,000 processes,
and 81,600,000 bytes at 100,000 processes. The 64-byte policy portion retains
all five binary virtual-heap words as layout obligations; the current B5
precursor does not yet implement their laws. These are requested Rust layouts,
not allocator usable size, metadata, PSS, or RSS.

For the focused geometry of eight young words, four old words, two cold slots,
and live lengths five, two, and one, the descriptor and backing sections are:

| Section | Requested bytes |
| --- | ---: |
| Descriptor | 48 |
| Young words | 64 |
| Young two-bit starts | 2 |
| Old words | 32 |
| Old two-bit starts | 1 |
| Cold slots | 48 |

Alignment brings B4's separate backing allocation to 208 bytes. Its 32-byte
owner core makes 240 out-of-line bytes across two live allocations. B5 places
the 32-byte header before the same sections, and alignment brings its one
allocation to 240 bytes. Including the process handle, both request 248 bytes
for this geometry. Their requested-byte equality is important: B5's measured
candidate advantage is one allocation and one fewer projection dereference,
not a fabricated byte saving.

The paths remain mechanically distinct:

| Evidence | B4 unified boxed control | B5 coallocated leader | Bound |
| --- | ---: | ---: | ---: |
| Empty allocations | 1 | 1 | at most 1 |
| Inhabited live owner plus backing allocations | 2 | 1 | informational, structural placement stays 1 |
| Direct depth from `ProcessHeap` handle | 2 | 1 | at most 2 |
| Cold-slot depth | 2 | 1 | at most 3 |
| Cold-payload depth | 3 | 2 | informational |
| Direct `Arc` operations | 0 | 0 | 0 |

The B4 second allocation is final backing, not a descriptor-only placement
allocation, so it remained a valid historical control under the placement law.
B5 was not allowed to win merely by redefining that accounting category. Its
production proof still must cover actual allocation, projection, density,
growth, and workload evidence.

## Safe semantic evidence

The observation kernel proves properties that do not require raw pointers:

- dense byte-per-word and packed two-bit indexes return the same closed
  not-start, boxed, and cons state for arbitrary generated sequences;
- packed storage requests exactly `ceil(words / 4)` bytes and both lookups do
  constant indexed work;
- young, old, and cold lengths and capacities are separate descriptor fields;
- both retained planners accept the maximum flat object extent carried by the
  selected object header without a compile-time toy capacity;
- an empty geometry creates no backing section;
- length-above-capacity, execution-word semantic limit, arithmetic, and
  platform-layout failures have distinct typed rejections; and
- a stopped-relocation oracle injects failure at planning, allocation,
  rewriting, and before swap. Every rejection leaves young, old, cold, roots,
  backing identity, and authority receipt unchanged. Success records allocate,
  keep old readable during rewrite, rewrite roots, swap, and retire in that
  order. The authority receipt contains no backing address and remains
  unchanged.

This safe oracle is not pointer-provenance evidence by itself. The B4 packet
below exercised the same geometry and value laws through its raw allocation.
At tournament close B5 and the remaining behaviors had not received equivalent
evidence. ADR 0049 later selected B5 and carries those gaps into its production
admission work rather than extending the B4 tournament.

## First B4 raw evidence packet

The direct, default-off evidence feature now instantiates B4 without making it
a production owner. The complete live ownership handle is one niche-encoded
pointer to the actual 32-byte core. That core contains the real
`PublicationTargetMarker` and its sole backing pointer. No live shadow plan,
layout, or backing owner exists. Geometry, projection, growth source, and final
teardown begin by loading that core field.

An inhabited owner allocates a separate unified backing with a fully
initialized 48-byte descriptor, packed exact-start indexes, young and old
direct words, and cold slots. The descriptor uses an exact format signature
and B4 discriminant. It pair-ranks the young, old, and cold length-capacity
pairs into one canonical 256-bit geometry encoding and retains requested
allocation bytes. Direct coordinates use two 100-bit ranks and cold uses one
56-bit rank, which covers their exact semantic maxima. Alignment is fixed by
the section types and re-derived by the safe planner. Retirement copies the
descriptor reached through the core, decodes it canonically, reconstructs the
exact layout with that planner, clears `core.backing`, and only then drops and
deallocates with the reconstructed layout.

The descriptor's CRC-24 over canonical geometry and requested bytes is an
address-independent corruption diagnostic, not the safety argument for
deallocation. Soundness rests on private safe construction, no mutation after
publication, and exact decode plus planner reconstruction. A detected corrupt
descriptor is fail-closed: the core pointer is cleared, the backing is left
intentionally unreclaimed, quarantine and live requested bytes stay explicit,
and no deallocation is claimed. Explicit teardown reports the rejection;
ordinary drop fails loudly unless it is already unwinding.

The only safe access is a higher-ranked observation callback borrowing the
private thin owner. It returns copied inert values and reports. Compile-fail
tests prove that the scope cannot become `'static` and is neither `Send` nor
`Sync`. A separate source and public-item audit verifies that the feature
exports the borrowed scope and copied observation types, but no owned evidence
handle. No pointer, address integer, raw layout, backing reference, or
production authority leaves the audited module.

Stopped growth keeps the old allocation live while the transient replacement
copies values and exact-start metadata through repeated core observations and
initializes new word, start, and cold capacity. All planning, allocation,
initialization, descriptor validation, and old-layout reconstruction finish
before commit. A normal successful evidence commit publishes the prepared
allocation with one write to `core.backing`, immediately re-observes the exact
pointer as an implementation invariant, and then completes infallibly by
retiring the predecoded old backing. Test-only missed and null writes restore
the old valid core before retiring their candidate. The marker is minted only
after all fallible build preparation succeeds, so a marker-mint rejection
retires both prepared allocations without advancing either authority clock.

Generated deterministic matrices cover planning, typed allocation-shim
refusal, descriptor initialization, every young and old word progress
boundary, every packed-start byte boundary, every cold-slot progress boundary,
prepublication, and pre-swap for both build and growth. They also cover
empty-first growth, marker failure, exact, missed, and null swaps, observer
unwind, and exact signature, candidate, checksum, geometry, requested-byte,
and noncanonical descriptor corruption. Native properties compare the raw
result with the existing safe planner and packed-index oracle.

The internal ledger separates allocator attempts, refusals, calls, requested
bytes, and live allocations from measured candidate core, current backing,
and stopped-overlap bytes. Work counters distinguish fresh initialization from
live copying, actual core loads, descriptor and payload reads, pointer
resolutions, marker activity, swaps, and descriptor-based retirement. A
separate `stats_alloc` observer agrees exactly for normal allocation and
retirement. Its unwind observation confirms both candidate allocations retire;
panic machinery can add unrelated allocator activity. None of these values
claims allocator headers, usable size, reserved virtual memory, PSS, or RSS.

The Miri CI lane is pinned to `nightly-2026-01-19`, rustc commit
`0a3cd3b6b6e1fa8fd3c75c1d13d2e22e64273f49`, and Miri `0.1.0`
from that toolchain. Strict-provenance runs name the lifecycle, exhaustive
build fault, exhaustive growth fault, swap restoration, empty-first growth,
corrupt-descriptor quarantine, and observer-unwind groups explicitly.

This is deliberately incomplete B4 evidence. It did not implement B5,
attachment publication or slot reuse, roots or interior rewrites, collection,
cross-owner projection, density observations, allocator usable-size
observation, representative workloads, or a candidate-selection benchmark.
It therefore did not close the joined matrix or itself justify selection.

## Preliminary exact-start cost

The focused Criterion observation scans 16,384 identical shape positions in
each index. A short non-quiet run on the development host reported:

| Index | Requested bytes | Median scan | Median throughput |
| --- | ---: | ---: | ---: |
| Dense byte | 16,384 | 5.011 us | 3.269 billion words/s |
| Packed two-bit | 4,096 | 13.016 us | 1.259 billion words/s |

The packed index is four times smaller but about 2.60 times slower in this
L1-friendly sequential microbenchmark. That is a useful negative result, not
a reason to reject packed storage yet. Direct projection performs one lookup,
large heaps change cache behavior, and collection may scan or rewrite the
metadata differently. The future kernel must benchmark representative point
projection, allocation, relocation, and collection against both encodings.
This short observation is not the ADR 0009 realistic-workload gate and does
not need a quiet host.

## Unsafe policy ruling

The two policy paths are not equivalent:

| Policy | Consequence | Ruling for production RegionSet storage |
| --- | --- | --- |
| ADR 0009 algorithm feature split | Requires a default safe implementation with the same behavior and realistic evidence for the unsafe alternative | Rejected as the representation policy. The available safe physical fallbacks violate mandatory owner bytes, allocation count, depth, or address stability. A feature split would therefore compare different process layouts and invalidate one common production density and projection evidence set. |
| ADR 0013 and ADR 0041 as amended by ADR 0046 | Classified eventual RegionSet backing as a canonical foundation representation separate from the word while withholding production authority | Authorized one default-off, production-unreachable B4 and B5 evidence kernel. ADR 0049 subsequently selected B5 as the sole 64-bit production representation and requires deletion of B4 and the tournament surface before 5b. |

ADR 0009 still governs a later swappable collector, growth heuristic, or other
unsafe algorithm operating on the same canonical storage representation. It
does not justify shipping a structurally noncompliant safe RegionSet beside a
different unsafe production RegionSet. ADR 0046 explicitly extends the
foundation-representation policy class to separate RegionSet ownership in two
stages. Its historical evidence stage remains default off and
production-unreachable: the direct-crate feature compiles B4 under the audited
module and shared harness but has no facade forwarding, runtime consumer,
production constructor, or public production API. ADR 0049 completes the
selection stage with B5 and turns B4, the feature, and the temporary harness
into deletion inputs rather than current candidates.

## Mandatory admission matrix

These are admission gates, not optional polish:

| Gate | Required evidence before B5 production |
| --- | --- |
| Provenance and lifecycle | One narrow audited allocation module; checked layout, initialization bitmap or equivalent, projection, growth, drop, and exact deallocation reconstruction; old allocation remains live through stopped rewrite; no pointer or reference survives retirement |
| Miri | Empty, first allocation, every section alignment, maximum representable layout rejection, partial initialization, growth, successful swap, each failed preparation stage, drop, stale address, and cross-owner projection |
| Property differential | Safe semantic oracle versus candidate for exact-start and shape, arbitrary object extents, young and old relocation, cold growth and slot reuse, stale generations, cross-domain rejection, and receipt independence from backing address |
| Fault injection | Every fallible allocation and initialization point before publication, root and interior rewrite, pre-swap, post-swap infallible completion, teardown, and allocation-clock exhaustion, all with exact conservation |
| Counters | Requested and allocator-observed bytes, live and peak allocations, padding, usable size, projection dereferences, index operations, root rewrites, copies, and `Arc` operations at empty, one-object, growth-boundary, 10,000-process, and 100,000-process densities |
| Benchmarks | Dense versus packed point projection and scan; B5 allocate, project, young grow, old grow, cold grow, collect, and drop against the safe semantic reference and current production control; realistic process and message workloads; pinned OTP density and runtime reference |
| Feature matrix | Migration safe oracle, the one canonical kernel under every collector algorithm, old arena and legacy ABI rejection, default build isolation, and full workspace integration before cutover |

Allocator-observed usable size is mandatory because the checked planner reports
only requested layout. Miri and the safe oracle must exercise the actual raw
kernel, not a parallel mock. The benchmark gate must include complete
operations and representative workloads, not only the exact-start
microbenchmark above.

The historical B4 packet closes only the lifecycle subset it implemented as
decision evidence. The selected B5 production proof still must close its raw
lifecycle, roots and interior rewrite, collection, current-main density,
usable-size observation, and representative workloads. Published attachment
is not part of that matrix. It is independent optional 5c work that would need
fresh evidence after heap-only 5b. In particular, the requested-byte
`stats_alloc` cross-check is not allocator-usable-size evidence.

## Next implementation boundary

ADR 0046 authorized the historical evidence-only raw tournament, not a Slice
5b conversion. Its default-off
`dreamvm-term/unsafe-region-set-storage-tournament` feature implements the B4
lifecycle packet as the falsification control. ADR 0049 does not extend that
tournament: it selects B5 and places its production implementation in
`execution_word/region_set/storage.rs`.

The next implementation boundary is therefore the selected B5 durable owner,
including checked partial initialization and teardown, provenance-derived
projection, three-clock qualification, stopped relocation, root and interior
rewrite, collection, current-main density, usable-size observation, and
representative workload evidence. Attachment publication or reuse is excluded
from this heap-only 5b proof. A later 5c proposal would need a separate current
schema, clocks, quiescence, retirement, reuse, layout, and density decision.
B4, the feature, selectors, report and session types, hot ledger, quarantine,
attachment-initialization evidence, and fault scaffolding are deleted before
B5 production. No temporary sidecar, secondary owner, safe representation
fork, or production selector is permitted.

## Reproduction

Run the focused safe proof and property packet:

```console
mise exec -- cargo test -p dreamvm-term --no-default-features \
  --features term-heap-kernel-migration storage_kernel --lib
```

Run the exact-start observation benchmark:

```console
mise exec -- cargo bench -p dreamvm-term --no-default-features \
  --features term-heap-kernel-migration \
  --bench region_set_storage_kernel
```

Both commands leave production term storage unchanged. The layout and property
evidence is load independent. Criterion time is supporting evidence only until
a quiet-host checkpoint is warranted.

Run the real B4 lifecycle, fault, property, and requested-byte packet:

```console
mise exec -- cargo test -p dreamvm-term --lib --no-default-features \
  --features unsafe-region-set-storage-tournament storage_kernel
mise exec -- cargo test -p dreamvm-term --no-default-features \
  --features unsafe-region-set-storage-tournament \
  --test region_set_storage_allocations
mise exec -- cargo test -p dreamvm-term --no-default-features \
  --features unsafe-region-set-storage-tournament \
  --test region_set_storage_ui
```

Run the pinned Miri subset used by CI:

```bash
tests=(
  execution_word::region_set::storage_kernel::tests::b4_miri_lifecycle_growth_and_retirement_use_the_live_core
  execution_word::region_set::storage_kernel::tests::b4_miri_build_fault_matrix_covers_every_progress_boundary
  execution_word::region_set::storage_kernel::tests::b4_miri_growth_fault_matrix_preserves_live_core_state
  execution_word::region_set::storage_kernel::storage_kernel_raw::tests::b4_miri_swap_failures_restore_old_core_and_retire_candidate
  execution_word::region_set::storage_kernel::storage_kernel_raw::tests::b4_miri_empty_first_growth_commits_one_backing_pointer
  execution_word::region_set::storage_kernel::storage_kernel_raw::tests::b4_miri_observer_unwind_runs_private_owner_guard
)
for test_name in "${tests[@]}"; do
  MIRIFLAGS=-Zmiri-strict-provenance \
    cargo +nightly-2026-01-19 miri test -p dreamvm-term --lib \
      --no-default-features \
      --features unsafe-region-set-storage-tournament \
      "${test_name}" -- --exact
done
MIRIFLAGS="-Zmiri-strict-provenance -Zmiri-ignore-leaks" \
  cargo +nightly-2026-01-19 miri test -p dreamvm-term --lib \
    --no-default-features \
    --features unsafe-region-set-storage-tournament \
    execution_word::region_set::storage_kernel::storage_kernel_raw::tests::b4_miri_corrupt_descriptor_clears_core_and_quarantines_backing \
    -- --exact
```

Only the corruption invocation disables Miri's process-exit leak check. That
test proves the fail-closed terminal whose contract intentionally leaves the
untrusted allocation live and records it as quarantined. Every ordinary
lifecycle group retains leak checking.

These commands produced no B4 versus B5 selection result and no representative
benchmark result. ADR 0049, not this historical command packet, selects B5.
