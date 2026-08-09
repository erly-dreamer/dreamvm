# Compact RegionSet storage-kernel tournament

Status: joined authority and backing tournament complete, ADR 0046 authorizes
one evidence-only raw tournament, A1+B5 retained as the leading hypothesis,
A1+B4 retained as its falsification control, no production representation
selected

## Outcome

No production `RegionSetOwner` storage kernel is selected. The tournament does
close the safe-design search and narrows the next review to two mechanically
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
  words and start metadata, and cold slots. It is the retained leading
  hypothesis. An inhabited owner still has one allocation.

Both backing candidates require allocation-layout and provenance operations
that safe Rust cannot supply. This packet writes no unsafe code, creates no
production constructor, and changes no process, heap, collector, mailbox, or
publication path. It implements only safe checked layout planning, paired
exact-start observations, and semantic transaction tests behind
`term-heap-kernel-migration`.

Machine-readable candidate reports use four evidence states. `Proved` means
concrete code in this packet or an existing authority path mechanically
establishes a property. `Projected` means the design is expected to supply it
but no candidate implementation does. `Unproven` marks a mandatory admission
obligation. `Disproved` records a known structural failure. Retention and
evidence are independent: a retained leader may still have unproven fields.

`RetainedLeader` is deliberately not `Selected`. B5 cannot become production
storage until its pointer provenance, checked construction and deallocation,
stopped relocation, receipt and address independence, typed allocation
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

| ID | Organization | Full-marker core | Typed fallible growth | Stable direct address | Arbitrary contiguous object | Result |
| --- | --- | ---: | --- | --- | --- | --- |
| B1 | Standard `Vec`, boxed slice, or `SmallVec` owners | at least 96 bytes for three `Vec` owners | yes for `Vec` reserve | no across implicit growth | yes | reject layout, depth, and relocation |
| B2 | Third-party thin vectors | 48 bytes for three handles | no | no across implicit reallocation | yes | reject fallibility, stability, local audit, and core size |
| B3 | Three local one-word owners | 48 bytes | unproven | unproven | projected | reject joined 40-byte core bound |
| B4 | Full marker plus separate unified backing | 32 bytes | unproven | unproven | projected by checked layout only | retained control |
| B5 | Full marker coallocated with all sections | 32-byte empty header | unproven | unproven | projected by checked layout only | retained leader, not selected |
| B6 | Fixed or chained segmented backing | shape dependent | yes | only within blocks | no arbitrary contiguous object or bounded chain lookup | reject |
| B7 | Huge virtual reservation | shape dependent | OS dependent | yes | yes | reject density, portability, and independent policy |

B2 and B3 do not become compliant by calling their storage backing rather than
representation. The full marker plus three pointers is 48 bytes before any
backing. B4 and B5 instead need only one backing organization and retain the
full marker in 32 bytes.

For B4 and B5, the report marks only zero empty requested backing and
independent logical descriptor geometry as proved. Arbitrary contiguous
storage, lazy physical cold allocation, and bounded implemented projection are
projected. Typed fallible growth, stable addresses, and locally auditable
ownership are unproven. Independent physical growth is disproved by the
unified organization: growing any section requires a stopped relocation of the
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

Replacing the current 72-byte safe `ProcessHeap` with the existing 32-byte
policy-plus-handle model and adding the 32-byte owner allocation gives 776
requested bytes per empty process, 7,760,000 bytes at 10,000 processes, and
77,600,000 bytes at 100,000 processes. These are requested Rust layouts, not
allocator usable size, metadata, PSS, or RSS.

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
for this geometry. Their requested-byte equality is important: B5's current
advantage is one allocation and one fewer projection dereference, not a
fabricated byte saving.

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
allocation, so it remains a valid control under the placement law. B5 must not
win merely by redefining that accounting category. It must win on actual
allocation, projection, density, growth, and workload evidence.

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

This is a semantic oracle, not pointer-provenance evidence. It does not prove
that a future raw allocation is constructed, projected, grown, or dropped
soundly.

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
| ADR 0013 and ADR 0041 as amended by ADR 0046 | Classifies eventual RegionSet backing as a canonical foundation representation separate from the word, while withholding production authority | Authorizes one default-off, production-unreachable B4 and B5 evidence kernel only. A later ADR must select one exact implementation before production authority exists. |

ADR 0009 still governs a later swappable collector, growth heuristic, or other
unsafe algorithm operating on the same canonical storage representation. It
does not justify shipping a structurally noncompliant safe RegionSet beside a
different unsafe production RegionSet. ADR 0046 explicitly extends the
foundation-representation policy class to separate RegionSet ownership in two
stages. Only its evidence stage is active: one default-off direct-crate feature
may compile the real B4 and B5 candidates under one audited module and shared
harness. It has no facade forwarding, runtime consumer, production
constructor, or public API and is ineligible for release or default
enablement. The later selection stage remains blocked.

## Mandatory admission matrix

These are admission gates, not optional polish:

| Gate | Required evidence before selection |
| --- | --- |
| Provenance and lifecycle | One narrow audited allocation module; checked layout, initialization bitmap or equivalent, projection, growth, drop, and exact deallocation reconstruction; old allocation remains live through stopped rewrite; no pointer or reference survives retirement |
| Miri | Empty, first allocation, every section alignment, maximum representable layout rejection, partial initialization, growth, successful swap, each failed preparation stage, drop, stale address, and cross-owner projection |
| Property differential | Safe semantic oracle versus candidate for exact-start and shape, arbitrary object extents, young and old relocation, cold growth and slot reuse, stale generations, cross-domain rejection, and receipt independence from backing address |
| Fault injection | Every fallible allocation and initialization point before publication, root and interior rewrite, pre-swap, post-swap infallible completion, teardown, and allocation-clock exhaustion, all with exact conservation |
| Counters | Requested and allocator-observed bytes, live and peak allocations, padding, usable size, projection dereferences, index operations, root rewrites, copies, and `Arc` operations at empty, one-object, growth-boundary, 10,000-process, and 100,000-process densities |
| Benchmarks | Dense versus packed point projection and scan; B4 versus B5 allocate, project, young grow, old grow, cold grow, collect, and drop; safe semantic reference; realistic process and message workloads; pinned OTP density and runtime reference |
| Feature matrix | Migration safe oracle, the one canonical kernel under every collector algorithm, old arena and legacy ABI rejection, default build isolation, and full workspace integration before cutover |

Allocator-observed usable size is mandatory because the checked planner reports
only requested layout. Miri and the safe oracle must exercise the actual raw
kernel, not a parallel mock. The benchmark gate must include complete
operations and representative workloads, not only the exact-start
microbenchmark above.

## Next implementation boundary

ADR 0046 authorizes the next change as an evidence-only raw tournament, not a
Slice 5b conversion. One default-off direct
`dreamvm-term/unsafe-region-set-storage-tournament` feature implements B4 first
as the falsification control, then B5 in the same audited module against the
identical descriptor, index, fault, and benchmark harness. It cannot enter a
production composition or create a production owner. B5 can be selected only
by a later ADR after the complete matrix closes. That later decision also owns
whether neutral structural necessity can satisfy or amend ADR 0009's
production measurement bar. A failed B5 leaves B4 available for comparison; a
failed B4 does not make B5 correct by default.

If neither candidate clears the evidence, the raw feature and module are
deleted, production stays unchanged, and the 40-byte placement bound reopens
only with a measured full-process compensation. No temporary sidecar,
secondary owner, safe representation fork, or production constructor is
permitted while the decision is open.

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
