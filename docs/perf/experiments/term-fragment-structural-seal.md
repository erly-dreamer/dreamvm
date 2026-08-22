# Fragment structural seal evidence

Status: implemented proof-only C1 packet, consumed into canonical
`FragmentBackingV1` and full-locus shared root identity by the local Fragment
lifecycle

## Outcome

The term-kernel precursor proves that unpublished Fragment words form one
finite self-contained DAG over the admitted cons, tuple, finite-float, and
canonical-bignum layouts plus structurally sealed flat maps. A flat map keeps
an even alternating field sequence in its exact physical order; this seal does
not assert semantic key order or uniqueness. It consumes the candidate, normalizes dense segment
identity, freezes typed root locations and segment buffers, and retains packed
exact-start metadata on success. Rejection consumes storage. It does not create
a production Fragment owner.

[ADR 0041](../../decisions/0041-separate-execution-words-from-term-ownership.md)
owns the structural laws. The
[term and heap migration design](../../design/term/term-heap-kernel-migration.md)
owns the production sequence. The
[word proof](term-heap-word-proof.md) already supplies the private
`FragmentStorageWord` and checked coordinates. This packet is the next proof,
not a replacement for the later manifest, lifecycle, or RegionSet joins.

## Authority boundary

| The candidate owns or proves | The candidate does not own or prove |
| --- | --- |
| Private segment buffers and exact published extents | VM identity or semantic-domain authority |
| Exact object starts, spans, and admitted shapes during validation and as a retained packed index | Nonzero Fragment owner generation |
| A nonempty immutable table of packed typed root locations | `RootId`, `OwnedTerm`, `DetachedTerm`, or public projection |
| Canonical local words and exact local edge targets | An `ExternalManifest`, external lease, or descriptor owner |
| Complete root-union reachability and local acyclicity | `RegionSet`, process heap, literal, or GC authority |
| Consuming success or structural storage cleanup | `Building`, `SealedUnique`, `Retired`, sharing, transfer, attachment, adoption, or integration |

The successful result is `StructuralFragmentSealSuccess { proof, report }` in
private form. Its 592-byte report remains caller-owned observation. Splitting
the result leaves only immutable runtime-required backing in the proof. That
proof may be moved or shared safely as ordinary Rust data, but it is not a BEAM
value or transferable Fragment carrier. The production join must still bind VM
identity, owner generation, exact descriptors and manifest, and the
`fragment-v1` consuming lifecycle.

The first such join is now implemented for the descriptor-free local families
in the [unique Fragment lifecycle packet](term-fragment-unique-lifecycle.md).
It consumes this proof without adding a storage projection. It stops at a
pre-RegionSet `UniqueAttachmentCandidate`, so this structural packet still does
not claim attachment or projection authority.

## Root contract

Every successful candidate exports at least one compound root. A root is one
private eight-byte packed `FragmentRootLocation` containing:

- one checked 28-bit, one-based `SegmentId`;
- one checked 33-bit `WordOffset`; and
- one boxed-or-cons `RootShape`.

The exact internal field placement remains private. Layout assertions require
an eight-byte size and alignment. The type has no constructor from raw bits in
ordinary code and no conversion to or from `FragmentStorageWord`. Reusing a
compatible bit allocation internally does not change that type separation. A
root is metadata and never consumes a word in a segment.

A boxed root targets the exact header word of an admitted tuple, finite float,
or canonical bignum. A cons root targets the first word of an exact two-word
cons cell. Segment zero, a missing segment, an offset past the published
extent, an interior word, and a shape mismatch fail seal. The immutable root
table retains exactly `8 * R` requested bytes before allocator overhead.
Repeated root locations are allowed because two exported results may
intentionally name the same object.

Candidate IDs must form the one-based dense set `1..=S`. Seal accepts any input
order and normalizes it in place with at most one placement per segment. A
duplicate or missing ID fails as a segment or extent rejection. The resulting
sealed segment slice therefore maps `SegmentId - 1` directly to one normalized
segment in O(1) work without a retained hash table or radix directory.

Portable small integers, atoms, and nil use `Inline(PortableImmediate)` at an
owned boundary. They bypass Fragment construction rather than entering a raw
root-word table. A zero-root candidate always fails, including one with no
objects, one with only capacity, and one whose segment contains initialized
objects.

## Object and extent contract

The current scanner set admits exactly four shapes:

- a cons cell is two headerless term-bearing words; and
- a tuple is one canonical `ObjectKind::Tuple` header followed by exactly its
  payload count of term-bearing words;
- a finite float is one `ObjectKind::Float` header plus one exact raw IEEE-754
  word, preserving signed-zero bits and rejecting infinities and NaNs; and
- a canonical bignum is one `ObjectKind::BigInt` header, one closed sign word,
  and one or more little-endian `u64` limbs with a nonzero high limb and a
  value outside the canonical i61 arm.

All other `ObjectKind` values remain structurally decodable schema values but
fail this seal as `UnsupportedObjectKind`. A kind joins only when its immutable
scanner identifies every term field, scalar field, padding rule, and future
descriptor position exactly. A generic payload walk or inferred Rust enum
layout is not sufficient.

Each segment distinguishes its allocation capacity from its published word
extent. Capacity after the published extent may remain unused, which permits a
zero-copy seal without trimming an allocation. No object record, object span,
or initialized word may remain in that capacity. Inside the published extent:

- every word belongs to exactly one admitted object;
- object spans do not overlap and leave no gap;
- every term field is a canonical immediate or local boxed or cons reference;
- every local reference resolves to an exact object start with matching shape;
  and
- every initialized object is reachable from the union of exported roots.

Every sealed segment retains one two-bit start kind for each published word.
The closed codes are none, boxed, cons, and reserved. Query first admits boxed
or cons through that table. Only then does the header become the sole tuple,
float, or bignum discriminator, or the scanner validates the two-word cons
extent. A header-looking bit pattern at an unmarked payload position and the
second word of a cons therefore remain interiors rather than forged starts.

An abandoned builder object is not retained slack. The builder must remove it
from initialized storage, compact it into the reachable graph before this
proof, or accept a typed seal rejection. Merely lowering the published extent
around initialized words is invalid. A structurally sealed candidate cannot
retain an initialized orphan object.

## Iterative validation

For `S` segments, `W` published words, `E` local edges, and `R` roots, the
complete seal remains `O(S + W + E + R)`. The candidate supplies or builds an
exact object-start lookup with bounded constant-time target resolution. The
validation pass uses a temporary dense `usize` slot per published word. The
sealed result replaces that lookup with the retained two-bit start-kind table.
Its construction work and requested bytes are counted separately from
temporary validation storage.

The first implementation follows these logical passes:

1. Normalize segments into their dense identity positions in O(S), then
   validate capacities, published extents, sorted object records, non-overlap,
   and complete published-word coverage.
2. Run the exact admitted scanner over each object. Decode every term field and
   scalar payload, then validate each local target's segment, bound, exact
   start, and shape.
3. Validate every packed root location through the same object-start index.
4. Traverse depth-first and iteratively from one root at a time with white,
   gray, and black object state. An explicit frame retains the next field to
   scan. Mark an object gray on entry and black only after its final field. An
   edge to gray is a cycle. An edge to black is valid DAG sharing. A repeated
   root therefore observes the completed black object rather than being
   premarked gray with the complete root set.
5. Require the number of black objects to equal the number of indexed objects.
   On a reachability failure, count every remaining object and the words in its
   span as unreachable.
6. Discard validation-only state and pack each admitted object start into the
   retained two-bit table without copying or rewriting a payload word.

The first implementation need not retain an adjacency table. It may rescan
term fields during the traversal, provided the observer reports layout-edge and
traversal-edge examinations separately. That constant factor remains within
the selected complexity and avoids retaining `O(E)` metadata without evidence.
No validation path recurses through the native call stack.

The color state needs at most two logical bits per object. A byte-per-object
implementation is acceptable initially when its actual requested bytes are
reported. The explicit worklist is `O(H)` entries for maximum active graph
depth `H`. Each entry's requested size, length, capacity, and peak are part of
the packet. Mutating payload words as temporary color storage is not selected:
cons cells have no header, failure restoration complicates the proof, and the
side-memory cost must be measured before adding that complexity.

Successful seal moves or freezes the existing segment and root allocations. It
performs zero payload-word copies and zero reference swizzles. The builder
ledger, dense validation lookup, object metadata, adjacency, root targets,
color state, and worklist are discarded after success. Each private
`SealedFragmentSegment` retains only normalized identity, exact extent, the
original word allocation, and the packed start table. The proof retains packed
roots. It does not retain the observation report.

On the supported 64-bit target, the packed index owner is 16 bytes and the
complete sealed segment record is 56 bytes. One segment with `W` published
words requests exactly `ceil(W / 4)` index bytes and represents
`4 * ceil(W / 4)` positions, so capacity padding is at most three positions.
The full-stride ratio is 3.125 percent of payload bytes. The dense choice is a
local Fragment correctness baseline, not completion of the later compact
external view or evidence that tiny fragments should retain this encoding
forever.

## Cycle and sharing law

The graph admits shared DAGs and rejects every local cycle:

- repeated roots and a diamond that shares one tuple or cons tail succeed;
- a cons tail that names itself fails;
- a tuple field that names its own header fails;
- a two-object or longer same-segment cycle fails; and
- a cycle whose edges cross segment boundaries fails.

This is a semantic termination requirement, not defensive formatting policy.
Comparison, hashing, formatting, ETF, copying, and later integration can rely
on sealed Fragment graphs being finite. They do not need to invent cycle
identity, ordering, hash, printed notation, or wire semantics.

## Pinned OTP evidence

The `mise.toml`-pinned OTP 29.0.5 source supports this boundary:

- `erts/doc/references/erl_nif.md` binds every `ERL_NIF_TERM` to one
  `ErlNifEnv`. A process-independent environment may retain several temporary
  terms, but `enif_make_copy` exports one selected source term. The mutable
  environment is construction storage, not the sealed exported value graph.
- `erts/emulator/beam/erl_nif.c` constructs complete immutable tuple and cons
  cells from terms already in the same environment. Its public constructors do
  not provide a term-edge backpatch operation that defines cyclic terms.
- `erts/emulator/beam/external.c::decoded_size` starts with one remaining term
  and expands the finite ETF subterm grammar. `dec_term` constructs that term
  iteratively. ETF defines no general local graph-backreference tag or cyclic
  term contract.
- `erts/emulator/beam/copy.c` contains a sharing-preserving copier. The
  existence of that path makes DAG sharing real evidence to preserve, without
  defining cycles as BEAM values.

The NIF environment precedent does not justify publishing unreachable objects.
Unreturned allocations die with the construction environment. The closest
Fragment analogue is to discard or reject that abandoned work before sealing
the exported graph.

## Exact counter contract

The proof observer is local to the feature-gated candidate, uses checked
arithmetic, and contains no global atomics. Overflow returns a typed
inconclusive result before the packet can be accepted. One completed attempt
records exactly one success or one rejection reason.

### Work counters

- `seal_attempts`, `seal_successes`, and `seal_rejections`;
- one fixed rejection bucket for each of zero roots, segment or extent, object
  coverage, unsupported kind, malformed word, root target, edge target, cycle,
  unreachable object, temporary allocation, and counter overflow;
- `segments_checked`, `roots_checked`, and `published_words_scanned`;
- `objects_indexed`, `cons_objects`, `tuple_objects`, and
  `unsupported_objects`; FlatMap uses the existing aggregate object and field
  counters rather than widening the 592-byte report with another family field;
- `fields_decoded`, `layout_edges_examined`, and `local_edges_validated`;
- `traversal_objects_entered`, `traversal_edges_examined`,
  `shared_black_edges`, and `gray_cycle_edges`;
- `unreachable_objects` and `unreachable_words`; and
- `worklist_pushes`, `worklist_pops`, and `worklist_peak_len`.

### Storage counters

- segment live words, capacity words, and `capacity - published` slack per
  candidate and in aggregate;
- root count and retained root requested bytes, which equal `R` and `8 * R`;
- retained start-index published words, logical bits, representable word
  capacity, and requested bytes;
- color-state logical bits, physical length, capacity, and requested bytes;
- worklist length, peak length, capacity, element size, and requested bytes;
- adjacency length, capacity, and requested bytes, which are zero when the
  initial rescan design is used;
- aggregate temporary requested-byte peak and retained temporary requested
  bytes after seal, which must be zero; and
- `payload_words_copied` and `references_swizzled`, which must both be zero.

Requested-byte accounting is `capacity * size_of::<element>()` plus explicit
boxed-slice lengths. The 592-byte report itself is returned observation and is
not part of retained backing. Lifecycle live-byte accounting includes
`56 * S` sealed segment records, retained word capacity, packed start-index
bytes, and `8 * R` packed roots. It does not fabricate allocator headers or
RSS. Later density evidence records allocator and resident effects separately.

### Consuming cleanup counters

- candidates consumed into structural success;
- candidates consumed by structural rejection;
- segment and root allocations released after rejection; and
- attempted versus successful structural cleanup, with duplicate cleanup zero.

These counters name storage cleanup only. The observer has no lease-acquired,
lease-released, manifest-retired, attached, integrated, or shared-owner field.
Those belong to the later
[external manifest](external-manifest-lease-authority.md) and production
Fragment lifecycle joins.

The completed packet satisfies:

```text
seal_attempts = seal_successes + seal_rejections
payload_words_copied = 0
references_swizzled = 0
retained_temporary_requested_bytes = 0
duplicate_structural_cleanup = 0
```

On a successful reachability pass:

```text
traversal_objects_entered = objects_indexed
unreachable_objects = 0
unreachable_words = 0
```

## Evidence matrix

The original tuple-and-cons measurements established the retained index,
report, and zero-rewrite baselines. The rows below now state the superseding
current scanner and backing behavior. Historical counter values remain valid
because the numeric extension preserves those layouts and accounting fields.

| Case | Required observation |
| --- | --- |
| One empty tuple root | One boxed root, one tuple object, no edge, zero copy and swizzle |
| One proper and one improper list | Cons scanner visits two fields per cell and accepts nil or another value as the tail |
| Multiple roots with a shared diamond | Every object reached once, black sharing edges counted, no cycle |
| Repeated root location | Root count includes both exports while physical object count remains one |
| Cross-segment DAG | Local directory and shape checks succeed without rewriting a word |
| Unsorted dense segments | Seal normalizes identity and O(1) lookup preserves each exact segment |
| Duplicate or missing segment identity | One segment-or-extent rejection and consuming cleanup |
| Unused segment capacity | Published words remain exact and capacity slack is reported |
| Zero roots in empty and nonempty candidates | Typed zero-root rejection and one consuming cleanup |
| Root outside extent, at an interior, or with wrong shape | One root-target rejection before publication |
| Orphan tuple or cons | Exact unreachable object and word counts, followed by one consuming cleanup |
| Self and multi-object cycles | One gray edge rejection for each isolated fixture |
| Cross-segment cycle | One gray edge rejection with no native recursion or partial success |
| Every non-admitted `ObjectKind` | One unsupported-kind rejection until that kind gains an exact scanner |
| Finite float and canonical bignum | Exact payload bits and limbs survive seal, projection, sharing, and final retirement without copy or swizzle |
| Noncanonical boxed numeric | Nonfinite float, invalid sign, zero limb set, high-zero limb, and bignum values in the i61 arm fail before publication |
| Malformed coverage and word states | Object beyond the published extent, overlap, interior gap, unclaimed word, direct process reference, non-value, forwarding, free, uninitialized, reserved, and noncanonical values fail closed |
| Forged payload header and cons interior | Start-kind lookup rejects the unmarked word before header or extent validation |
| Full backing locus | Segment 513 resolves, shares, and retires through full `SegmentId` plus `WordOffset`; only the historical compact 5c view rejects its coordinate |
| Report separation | The 592-byte report leaves scope while the proof and lifecycle still retain backing, and no owner projects it later |
| Deep chain beyond native-stack tolerance | Worklist peak is reported and the seal completes without stack overflow |
| Wide tuple and many roots | Work, root bytes, and temporary capacity scale with the named dimensions |
| Arbitrary generated candidates | Every input either produces the same result as a small independent graph oracle or one typed rejection without panic |

The deep, wide, shared, and multi-segment rows run at increasing deterministic
sizes. Report the exact counter slope before adding wall-time evidence. The
existing [Fragment tournament](term-fragment-tournament.md) remains construction
and retention evidence, not proof that this stricter production-shaped seal has
landed.

## Implemented evidence

The feature-gated `dreamvm-term` proof now supplies a thread-bound consuming
`FragmentStorageSealCandidate` and an inert `Send + Sync`
`ValidatedFragmentStorageProof`. `StructuralFragmentSealSuccess` returns that
proof beside the completed observation report and can split them without
reconstruction. The report is exactly 592 bytes and does not enter the proof or
unique lifecycle. Segment words, packed roots, start metadata, and their private
coordinates have no public result projection, mutator, raw reconstruction, or
cross-type conversion.

The implementation normalizes dense one-based segment IDs and uses a temporary
fixed-depth 28-bit radix directory plus one `usize` start slot per published
word during validation. Every local target therefore takes bounded directory
steps plus one indexed offset lookup. It retains a temporary resolved adjacency
array while walking the graph, then discards that array together with the
builder ledger, validation lookup, directory, tri-color state, root targets,
and explicit worklist. This keeps target resolution and traversal within
`O(S + W + E + R)` without a hash-table complexity qualification.

Successful proof retains the original segment word allocations, including
measured unused capacity, a two-bit-per-word start-kind table, normalized
segment records, and an exact boxed eight-byte root table. Requested bytes use
the actual lengths, capacities, packed byte lengths, and `size_of` values. O(1)
query tests admit the packed kind before tuple header and arity or cons extent.
They reject a tuple header placed at an unmarked cons interior and reject a
tuple whose forged arity crosses the exact extent. Seal copies and swizzles zero
payload words.

The lifecycle consumes that proof into `FragmentBackingV1`. Conversion moves
the existing segment and root allocations, retains full checked `SegmentId`
plus `WordOffset` identity, and revalidates each root against the retained
exact-start and shape index. It introduces no payload copy, swizzle, public
coordinate projection, or second root allocation. Internally forged proof
fixtures fail before lifecycle registration. The old 512-segment and
`2^24`-word coordinate is only a fallible historical 5c attachment view; it is
not a Fragment publication, sharing, or retirement bound.

Focused unit, property, and compile-fail evidence covers the matrix above. The
deep-chain case exercises an explicit heap worklist. A separate small graph
oracle adjudicates generated cyclic, unreachable, and complete DAG inputs.
Every structural rejection class and each injected allocation stage, including
retained start-index construction after an earlier segment was sealed,
consumes its storage once. Rejection reports all four retained start-index
fields as zero because no packed metadata survives the attempt. Compile-time
evidence keeps the candidate `!Send + !Sync`, keeps the successful inert proof
`Send + Sync`, and prevents root or retained storage projection and
reconstruction.

## Failure and unwind proof

The sealing API consumes the candidate. A typed error does not return storage
that can be sealed again. Safe Rust drop releases every unpublished segment,
root table, and temporary allocation once. Fault injection covers failure
while building the object index, allocating colors, growing the worklist, and
after detecting each malformed graph class.

Panic containment, if the owning caller provides it, observes the same storage
drop law. The report can leave scope before the proof joins the lifecycle; the
backing remains live until that proof or its unique owner retires. The
structural candidate contains no external carrier whose destructor could be
mistaken for lease retirement. The superseding local owner join repeats
failure injection after the report is gone with its exact validated manifest
and proves separate exactly-once retirement. Binary/BitBinary, Resource, and
MagicRef fixtures now add the closed concrete carriers, bijection, and
contained destructor evidence. MagicRef additionally pins the exact full
shell and contained payload law.
Other descriptor-bearing families must repeat that evidence after concrete
carrier acquisition.

## Acceptance and handoff

The packet passes when all structural fixtures, property tests, layout and
privacy compile proofs, counter equations, deep iterative traversal, and fault
injection succeed under the migration feature. Its focused commands are:

```console
mise exec -- cargo test -p dreamvm-term \
  --no-default-features --features term-heap-kernel-migration \
  --lib structural_fragment
mise exec -- cargo test -p dreamvm-term \
  --no-default-features --features term-heap-kernel-migration \
  --test execution_word_ui
MIRIFLAGS=-Zmiri-strict-provenance \
  cargo +nightly-2026-01-19 miri test -p dreamvm-term --lib \
    --no-default-features --features term-heap-kernel-migration \
    execution_word::structural_fragment::tests::boxed_numeric_scanners_reject_every_noncanonical_layout \
    -- --exact
```

Passing those commands originally authorized the tuple and cons manifest and
owner join, not a production constructor. The superseding local join now:

1. receives the report separately and consumes only the structural
   proof without weakening its root or graph laws;
2. moves its storage into `FragmentBackingV1`, retains full local coordinate
   identity, and adds exact VM identity and nonzero owner generation;
3. proves that inline and ordinary noncarrier scanners have zero descriptor
   edges, while every leased Binary/BitBinary, Resource, or MagicRef locus
   joins exactly one private manifest carrier;
4. proves real `Building` failure and terminal manifest conservation; and
5. moves the complete nonempty root table into one root group before
   registration and mints `SealedUnique` only after all structural and
   authority checks succeed.
