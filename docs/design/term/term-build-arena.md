# Bump-allocated boxed terms

Status: deferred. ADR 0028 adopted jemalloc for the `dreamvm` CLI and defines
the measurements that would justify revisiting this design.

## Why this design exists

DREAM currently allocates a heap object for each boxed term. In the normal
arena-enabled runtime, a process-local boxed value is backed by `Rc<Boxed>`;
detached values use atomic `Arc<Boxed>` backing. With the arena feature off,
boxed values use individually owned `Box<Boxed>` allocations. Cons cells are a
different case: the arena collector already stores them in process-owned bump
regions.

OTP stores many boxed values as flat word arrays in the process heap. A tuple,
for example, is an arity header followed by its elements. Allocation advances a
heap pointer, and garbage collection reclaims unreachable objects in bulk.
DREAM's extra allocation and reference-counting work is measurable on workloads
that build many tuples and maps.

The measurements in
[`term-arena-probes-2026-07-11.md`](../../perf/runs/term-arena-probes-2026-07-11.md)
showed that a pooling allocator removes most of that cost without changing the
term representation. ADR 0028 therefore made jemalloc the CLI default and
deferred the more invasive representation change described here.

This is not unfinished release work. Implement it only when one of the triggers
below is met.

## Trigger for implementation

Revisit this design when measurement demonstrates at least one of these cases:

- After allocator pooling, boxed allocation remains a large enough part of a
  real workload to pay for the unsafe code under ADR 0009.
- A supported deployment cannot accept a pooling allocator's resident-memory
  behavior, and bump allocation provides a measured improvement.
- A new boxed-build-heavy workload changes the cost and risk calculation.

Re-profile the current implementation before acting. The 2026 probe is evidence
for the decision, not a permanent prediction of future code.

## Proposed representation

The useful part of the proposal is deliberately narrower than "put every boxed
value in an arena." Only fixed-shape values whose interior is made of terms or
scalars are good candidates:

- tuples: an arity header followed by element words;
- flat maps: a size header followed by sorted key/value words;
- floats: a header and the floating-point bits; and
- small bignums: a sign and length header followed by digits.

Payloads with independent lifetimes or variable Rust-owned storage should stay
off heap. This includes binary storage, resources, HAMT maps, closures, match
contexts, native records, and identity-bearing values. An arena object may
contain a pointer to such a payload, but the payload keeps the appropriate
reference-counted ownership.

This hybrid keeps the optimization focused on values that map naturally to
OTP-style heap words. It also avoids forcing process-independent data into one
process's collection lifetime.

## Collector behavior

The arena collector already evacuates live cons cells and rewrites roots. A
boxed-term implementation would extend the same rules:

- A header records the object's kind and size.
- Collection copies the header and inline words to to-space.
- Each inline term slot is traced and rewritten.
- A forwarding mark ensures shared or cyclic structures move once.
- Unreachable arena objects disappear when from-space is reclaimed.
- Off-heap payloads reached through an arena object keep their existing
  reference-counted cleanup rules.

The collector must never infer object length from untrusted or partially
initialized memory. Constructors publish a valid header only after reserving
the complete object, and collection runs only while the process is stopped at a
defined scheduler boundary.

## Ownership boundaries

Arena-resident boxed values are process-local. The rules already used for cons
cells continue to apply:

- A send to another process copies the inline object into the destination
  process's arena.
- Detached storage such as ETS, `persistent_term`, timers, module literals, and
  Rust-owned terms receives an off-heap copy.
- Immutable off-heap payloads, such as binary bytes, may retain shared atomic
  backing when the existing copy contract permits it.
- Raw process-owned `Term` values remain `!Send + !Sync`.

The Rust interop boundary makes the detached case especially important.
`OwnedTerm` values may outlive a scheduler slot and cross threads, so an arena
implementation must treat conversion to detached atomic backing as a primary
operation rather than a fallback.

## Construction and failure safety

Term constructors should continue to present the current `Term::tuple`,
`Term::map_from_pairs`, and related APIs. When a process arena is installed,
eligible values allocate there. Outside a process slot, constructors use
off-heap storage. The caller should not need to choose a representation.

A builder for decoders may reserve a contiguous range, initialize it, then
publish the resulting term. If decoding fails before publication, it can rewind
the reservation or leave the unreachable range for the next collection. Any
off-heap payload acquired during the build still needs ordinary Rust cleanup;
bump allocation does not remove that responsibility.

## Implementation sequence

Keep each step independently testable:

- Add a variable-size reservation API to the process region without changing
  term representation.
- Move tuples into the arena and add header tracing, relocation, copying, and
  detachment for that one shape.
- If tuple results justify continuing, add flat maps, floats, and small bignums.
- Add a bulk-reserving builder for ETF, `binary_to_term`, and JSON decoding only
  after the representation is stable.

Do not combine payload-copy improvements such as adopting a `Vec<u8>` into
binary storage with this work. Those changes have different ownership rules and
can be measured and shipped independently.

## Acceptance gates

Each representation step needs more than microbenchmarks:

- differential term equality, ordering, hashing, ETF, exception, and message
  behavior against the pinned OTP version;
- process-copy, detachment, ETS, `persistent_term`, timer, literal, and Rust
  `OwnedTerm` coverage;
- cyclic and shared-structure collector tests, including root rewriting and
  off-heap cleanup;
- Miri and sanitizer coverage for the new header, reservation, and relocation
  code; and
- real workload measurements after allocator pooling, including instructions,
  cycles, peak memory, and long-running resident memory.

The feature remains governed by ADR 0009. A representation change should not
ship merely because it makes an isolated constructor faster.

## References

- [ADR 0028](../../decisions/0028-term-build-arena.md) records the allocator
  decision and revisit triggers.
- [Term arena probes](../../perf/runs/term-arena-probes-2026-07-11.md) contain the
  measurement method and raw comparison.
- [`dreamvm-term`](../../crates/dreamvm-term.md) documents the current term and
  detached-ownership model.
- [`dreamvm-gc`](../../crates/dreamvm-gc.md) documents the current arena collector
  and root contract.
