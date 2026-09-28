# `dreamvm-term`

Layer: 4 (see `crates/xtask/src/main.rs::layer_map`)

ADR 0049 selects coallocated B5 as the sole 64-bit physical owner; B4 and the
evidence tournament are deleted. The migration feature now has a real lower
consumer: `dreamvm-gc::ProcessHeap` embeds the B5 `RegionSetOwner` and drives
its typed build, transfer, and complete-root transactions. The full running,
stopped, detached, literal, public, metadata, and durable-holder conversion is
still the open Slice 5b integration boundary. The default runtime and final
collector have not switched. Slice 5c may separately select zero-copy
attachment after fresh evidence.

## Purpose

`dreamvm-term` owns DREAM's in-VM representation of BEAM values. The
interpreter, BIFs, mailboxes, process runtime, and distribution codecs all pass
`Term` values through this layer.

This is a VM-internal foundation crate, not the ordinary Rust application API.
Rust applications should normally use the codecs and owned values re-exported
by `dreamvm-native`; ETF belongs to `dreamvm-etf`, atom-limit policy belongs to
the VM atom table, and process or scheduler ownership belongs to higher layers.

## Public surface

The main public types are:

- `Term`, the tagged BEAM value, with constructors, type and immediate-storage
  predicates, projections, comparison, hashing, formatting, and
  destination-aware copying;
- `ReprView`, `ReprViewMut`, and `ReprOwned`, the supported ways to inspect or
  consume a term without exposing its tagged storage;
- `SortedMap`, `FunClosure`, `FunKind`, and `NativeRecord`, the structured
  payloads used by corresponding term variants;
- `AtomIndex`, `Pid`, `Port`, `Ref`, and `NodeName`, DREAM's VM-facing identity
  wrappers and re-exports;
- `VmIdentityDomain`, the hidden construction capability that gives one VM's
  runtime components an opaque shared identity and one atomic node/creation
  snapshot;
- `Arena`, `OffHeapScope`, and `OffHeapTerm`, the low-level process-heap and
  detached-storage boundary;
- `BitBinary`, `BinaryBuilder`, `BinaryMatchContext`, and their error and flag
  types, which implement the term-level part of BEAM bit syntax;
- `ResourceRef`, `ErasedResource`, and `MagicPayload`, which carry opaque Rust
  resources and magic-reference payloads through BEAM terms; and
- `portable_hash`, the borrowed adapter from `Term` to the canonical
  `erly-term-hash` implementation of OTP's `phash2` and legacy `phash`; and
- `BifRef`, `BifResolver`, and `BifSymbolizer`, the compact BIF operand handle
  plus its stable public-MFA, local-NIF, and inverse binding seams used by the
  IR and interpreter.

`Term` represents small and large integers, floats, atoms, references and magic
references, funs, ports, resources, pids, tuples, maps, nil, cons cells,
binaries, bitstrings, binary match contexts, and OTP native records. It also
has an internal non-value sentinel used to return exceptions from generated BIF
wrappers. That sentinel is not a valid mailbox or ETF value.

`MagicPayload` centrally contains an unwind from the destructor reached when
it releases the last owning `Arc` edge. This applies through ordinary `Term`,
`OffHeapTerm`, transfer, Fragment, and B5 ownership. It forgets the caught
panic payload and makes no destructor retry or completion promise. An
independently returned `downcast_arc` remains ordinary Rust ownership, so its
final drop may unwind. Weak observers do not retain the opaque program.

## Representation

`Term` is `#[repr(transparent)]` over one `u64`. This eight-byte layout is part
of the VM/JIT contract, but the tag layout and heap payload enum remain private.
Callers construct terms with methods such as `Term::int`, `Term::atom`,
`Term::tuple`, and `Term::cons`, then inspect them through `view()` or the
typed accessors.

Whole-byte binaries keep their backing window private. `as_binary()` and the
`ReprView` projections expose only value bytes; even `ReprViewMut::Binary` is a
read-only slice because binaries and their offsets are immutable. Ordinary
binaries retain the direct `Arc<[u8]>` path with no metadata allocation. A
private cold backing path carries one exact native-resource binary lease, one
binary accumulator's allocation, or canonical `Bytes` plus an ordinary,
native, or migration-only pinned-Writable retained root. The same storage
abstraction is threaded through
`BinaryData`, `BitBinary`, and `BinaryMatchContext`, so a large derived view
cannot accidentally lose its root during matching or an unaligned repack. The
outer `BinaryStorage` remains 16 bytes and all three value records remain 32
bytes. The cold native path adds two requested allocations beyond a preexisting
native allocation: 56 bytes for the binary lease and, on the pinned toolchain,
72 bytes for the retained wrapper ordinarily or 80 bytes with
`term-heap-kernel-migration`. Those are allocator `Layout::size()` requests,
not the 56-byte ordinary or 64-byte migration retained-storage payload sizes,
usable-size, or RSS claims.

### Binary accumulators

`Term::writable_binary` and `Term::append_writable_bitstring` model OTP's
writable refc binary, the representation behind `bs_init_writable` and the
`append` / `private_append` construction segments. The storage holds one
allocation and one in-word extent state. `Untouched` has logical end zero but
keeps the initial allocation hint as its pin-apparent byte extent. `Used(N)`
has logical end N and pin-apparent extent `ceil(N / 8)`. A checked zero append
preserves `Untouched` exactly, while a private zero append changes it to
`Used(0)`. Every nonzero append records the new used extent. This distinction
matches OTP's separate checked and compiler-proven private append paths without
widening the writable allocation.

An append writes its bits into the room after the accumulated value and takes
a larger allocation on OTP's `GROW_PROC_BIN_SIZE` schedule only when that room
runs out. Appending a fixed chunk N times therefore copies bytes proportional
to the finished value across a number of allocations proportional to its
logarithm.

Sole ownership of the allocation is the whole safety argument for writing into
the room after a value, and it doubles as OTP's writable flag.
`binary:referenced_byte_size/1` follows: an accumulator that owns its
allocation alone reports the whole allocation. A shared `Used` accumulator
reports its pin-apparent bytes, subject to OTP's rule that shrinking by fewer
than eight bytes retains the allocation. A shared `Untouched` accumulator
still reports the initial hint. A private zero append first changes that state
to `Used(0)`, so a shared observation then reports zero.

Writability is persistent lifecycle state, not an `Arc` strong-count guess.
Every accumulator cohort records its retained capacity, apparent extent, and
one current writer identity coherently. An old alias can observe and pin the
cohort but cannot become writable again after the current writer advances or
retires. Dropping an old alias does not reactivate the survivor. Match start,
cross-owner copy, and other OTP pin edges retire the writer for the whole
cohort. A derived binary or bitstring remains a readable view but receives no
writer qualification, even when it covers the full source range.

Under `term-heap-kernel-migration`, the same law is owner-mediated through the
selected binary descriptor and its `BinaryOwnerLease`. The descriptor epoch,
capacity, apparent extent, and current writer are changed only by the sole
RegionSet owner. Phase-one append commits capacity and writer state before
later bit-syntax puts, while tail completion requires that exact unpublished
writer and performs no allocation. Collection and owner replacement rewrite
every admitted descriptor root without creating a second mutable-byte
authority. The default configuration retains a purpose-bounded legacy cohort
only to provide the same BEAM-visible pin, capacity, and alias behavior while
the selected heap cutover remains feature-gated.

The allocation is charged where OTP charges it: `binary_overhead_words` sums
the reported allocation per refcounted header, so an accumulator's spare room
counts against the binary virtual heap exactly as OTP's `orig_size` does.

DREAM applies its binary system limit before reserving writable capacity.
`bs_init_writable` accepts a nonnegative OTP small integer as its hint and uses
1024 bytes for negative, noninteger, boxed, or DREAM-only wider immediates. A
valid OTP-small hint above DREAM's binary limit raises catchable
`error:system_limit` without allocating or changing X0. OTP 29 instead passes
that hint directly to its fatal binary allocator, so the differential uses
bounded hints and the source guard pins DREAM's deliberate resilience bound.

Use `Term::binary_subrange` for a checked byte view or
`Term::bitstring_subrange` for a checked bit view. Both copy extracted values
through OTP's 512-bit/64-byte on-heap threshold and share larger backing
allocations. `binary_referenced_byte_size` reports the retained allocation
for whole-byte values; `bitstring_referenced_byte_size` supplies the same
term-level projection when a caller already accepts partial bitstrings. Neither
exposes the owner or offset through ordinary value APIs. A large value
beginning at an unaligned bit offset keeps canonical value storage plus the
original retained root; small values release that root. Clone, destination
copy, detach, matching, comparison, and hashing preserve the value and
applicable root ownership.

The doc-hidden `NativeResourceAllocationManifest` is the closed cross-layer
lifetime seam for Rustler-compatible resource binaries. It exposes only the
canonical `Ref`, exact payload `TypeId`, and checked resources-layer recovery.
It has no byte-provider, callback, finalizer, registry, raw-pointer recovery,
or general owner surface. `dreamvm-resources` supplies the sole production
implementation and construction path, enforced by a workspace source guard.
`NativeResourceBinaryLease` consumes one higher-ranked byte selector, stores no
callback, and yokes that immutable window to the allocation. Each selector
mints a distinct owner-local BinRef identity even when two selectors retain the
same allocation. Derived aligned windows and unaligned repacks clone that one
binary lease, whose shared inner retains exactly one allocation-manifest edge.
The superseded generic compatibility-owner APIs and duplicate owner edge are
deleted.

The equally narrow `BinaryRefcInfo` and `Term::for_each_refc_binary` diagnostic
seam reports each structurally reachable retained root occurrence. It omits
ordinary values at or below OTP's 64-byte on-heap threshold, preserves shared
BinRef identity for large sub-binaries, charges distinct resource-binary
selectors separately, and reports the current DREAM strong-owner count. ETS
uses this for `ets:info(Table, binary)`; binary equality, ordering, hashing,
encoding, and ordinary byte projections never consult allocation identity.

Small integers in `[-2^60, 2^60 - 1]`, atoms, nil, and the non-value sentinel
are immediate words. Integers outside the immediate range become bignums.
Atoms carry an index into the process-wide immutable atom registry; their
canonical names are recovered when a projection needs an `AtomIndex`.
Cons cells and the remaining values use tagged pointers.
`Term::is_immediate` classifies that outer storage from the primary tag without
dereferencing a pointer or resolving an atom index. Collectors and copy
boundaries may use it to avoid work that cannot reach a heap payload.

The atom registry hashes name lookups across cache-line-separated shards.
Distinct names can be interned concurrently while an atomic cursor preserves
one monotonic 24-bit index space. Index resolution remains lock-free through
the append-only segmented entry store.

Small maps use `SortedMap`, a flat vector in strict BEAM key order.
`SortedMap::new` stable-sorts unsorted pairs and deduplicates them in place,
retaining the input vector's backing allocation. A later duplicate value wins,
matching `maps:from_list/1`, while the first equal key occupies the retained
slot. Equality, hashing, and comparison all traverse that storage directly, so
none of them allocates a temporary pair vector: the stored key order is already
the order map comparison needs. Maps above the 32-entry flat-map limit use the
HAMT representation. HAMTs with lifecycle-stable keys lazily retain one
ascending key schedule shared by unchanged clones, avoiding temporary sorting on
repeated comparison and hashing. A HAMT key containing a VM-local pid, port, or
reference retains no schedule, because distribution activation can change that
identity's visible node; each walk of such a map sorts one borrowed pair vector
in the currently visible order instead. Both comparison phases and hashing
address that vector by index, so an ordered walk costs one buffer per walked map
and `O(n log n)` key comparisons regardless of key shape.

The private tagged kernel is the crate's canonical representation. Its pointer
tagging, provenance recovery, allocation, cloning, and destruction operations
are the narrowly audited `unsafe` boundary approved by ADR 0013. Safe
constructors and projections discharge those contracts for ordinary callers.

## Selected execution-storage contract

The default runtime still uses the owning `Term`, but it is not the selected
endpoint for running or stopped VM storage. The feature-gated lower vertical
has already replaced the proof-only heap boundary.

[ADR 0041](../decisions/0041-separate-execution-words-from-term-ownership.md)
assigns this crate the private `execution-word-v1`, `fragment-word-v1`,
`object-header-v1`, `owner-descriptor-v1`, `region-set-v1` storage and
projection core, `persistent-map-store-v1`, and `external-manifest-v1`
contracts. The selected `ExecutionWord` is exactly eight bytes, is `Copy`,
has no drop glue, is inert `Send + Sync` storage, and performs no owner work
when copied or dropped. `ObjectStorageWord` has the same inert auto-trait law.
Neither word grants projection, provenance, lifetime, root, or mutation
authority. Raw words and owner slots remain private. `RegionSetOwner`,
Fragments, literal generations, and typed external manifests own every
referenced allocation and lease.

`dreamvm-gc::ProcessHeap` owns one `RegionSetOwner`. Its nonescaping
`ProcessTermScope` is the current purpose-specific consumer surface:

- `with_term_ref`, `with_term_ref_pair`, `project_list_cell_into`, and
  `project_tuple_element_into` provide owner-joined read access through
  `RegionSetTermRef` without exposing a raw word or owner. Its bounded
  structural-length projection preserves exact binary, tuple, and map sizes,
  caps list-spine inspection at the caller's limit, and keeps the nonzero
  fallback for other term families. The tagged-tuple predicate compares exact
  tuple arity and the leading canonical atom within the same nonallocating
  lexical read, without exporting the child word. Its binary projections lend
  a byte-aligned leased backing directly through a higher-ranked callback. An
  inline value decodes into a call-local 64-byte array. Partial bitstrings,
  match contexts, nonbinary values, and unavailable windows do not invoke the
  callback. The owned whole-binary and caller-buffer window operations now
  reuse this scoped projection, so a rejected copy still changes no caller
  storage;
- `RegionSetTermRef` classifies an integer as borrowed sign and magnitude, or
  as a float or nonnumber, without allocating a host bigint. Its resource
  projection lends one type-erased payload only for a higher-ranked callback;
  neither the cloneable `ResourceRef` owner nor explicit-close authority can
  escape that callback;
- `with_owner_pinned_term_ref_pair` joins one retained build pin and one
  sibling word to the same exact RegionSet publication stamp before lending
  either view through a higher-ranked callback. The pin remains available for
  its later atomic build, and neither execution word can escape;
- `RegionSetTermRef::visit_list` walks one spine iteratively under the same
  owner borrow. A higher-ranked callback receives each head and at most one
  improper tail, so neither a child handle nor its storage identity can
  escape. The explicit caller limit remains exact, an owner-validated repeated
  cons coordinate reports `Cycle`, and early callback stop inspects no later
  cell;
- `RegionSetTermRef::walk_selected` lends a cap-free depth-first sequence of
  `Enter` and `Leave` events. Its closed control vocabulary selects one tuple
  element or one cons cell at a time. The hidden heap-backed work stack and
  active-path coordinate set reserve before mutation, distinguish a real
  cycle from a shared acyclic descendant, and expose neither an execution word
  nor a coordinate;
- `detach_message_root_batch` creates one exact move-only mailbox cohort;
- `prepare_fragment_root_install` admits a sealed Fragment root batch;
- `prepare_same_vm_owned_term_install`,
  `prepare_same_vm_owned_term_cohort_install`, and
  `prepare_same_vm_owned_term_import_batch_install` admit immutable shared
  values; and
- `prepare_term_build` consumes a `PreparedTermBuildPlan` into unpublished
  destination slots.

The scoped binary observations are an internal kernel seam, not the selected
native authoring endpoint. Their higher-ranked callback prevents a leased
slice or inline fallback from escaping the exact owner borrow. They expose no
lease, descriptor, owner, match-context source, or execution word. This packet
does not activate the selected SDK `DecodeRef<'a>` path; that authoring adapter
must preserve its own call lifetime over the kernel callback before it can
replace the current public codec boundary.

The direct plan builder also admits canonical `Ref`, `Port`, `Pid`, and
`ResourceRef` identities, exact signed or unsigned machine integers, and
finite floats. Local identities are qualified against the destination VM
before allocation; external identities retain their node-incarnation leases.
Integers stay inline when they fit i61 and otherwise become normalized
resident big integers. Floats retain their exact IEEE-754 bits, including the
distinction between negative and positive zero, and reject nonfinite host
values before publication. Resource construction contains the descriptor
owner before the first fallible reservation, so reserve failure and rollback
cannot unwind through a hostile resource destructor.

Flat maps may use `ordered_atom_map` when the caller already owns a strictly
ordered atom-key sequence, or `canonical_map` for arbitrary keys constructed
by the same owner-free plan. The latter takes explicit pair, comparison,
semantic-work, and semantic-workspace budgets. It admits every reachable key
edge and scalar byte or limb before sorting, proves a comparison upper bound,
and rejects before mutation when that complete envelope does not fit. It uses
the persistent-map exact semantic kernel and a bounded stable merge order,
retains exact integer and float keys separately, and applies the
`maps:from_list/1` rule that the last exact duplicate wins. Direct and fused
installs share the existing
`ResidentFlatMapDescriptor` path, publish alternating key and value children
with the `CanonicalAtBuild` marker, and preserve the enclosing transaction's
root rewrite, alias, rollback, and fault laws.

Three purpose-bound extensions preserve the same single-transaction law.
`RegionSetPinnedTerm` captures one opaque lexical resident value for an
enclosing build or terminal handoff without publishing another root. The
consumer receives no joined view and must requalify the pin against the exact
owner before installation. Fused module-literal builds
import up to the ordered Attr and CInf roles while constructing their enclosing
value. Fused `OwnedTerm` builds import an arbitrary ordered cohort and construct
its enclosing value. In every case imported roles exist only as private build
inputs; the sole published result is the enclosing destination-owned root.

Every preparation receives the scheduler's complete mutable
`ExecutionWord` root inventory before it consumes a source. It resolves atoms,
checks arity and provenance, reserves scratch, and returns typed failure with
the source intact before publication. Its move-only terminal settles the B5
owner, rewritten roots, output slots, and binary virtual-heap accounting
without a new fallible publication step.

`OwnedTerm` retains a portable immediate or one shared Fragment root.
`OwnedTerm::as_resource_ref` is the narrow native-resource projection on
that owner. It validates a resource-shaped root and its manifest join before
cloning the exact `ResourceRef`; other shapes return `None`. The cloned
handle shares the existing allocation and closed state. It carries the
ordinary explicit-close capability of `ResourceRef`, while exposing no
resident word or Fragment coordinate.
`OwnedTermCohort` proves that all compound roles share one backing so one copy
plan preserves aliases. The import-batch path groups independently backed
`OwnedTerm` values into one destination transaction. `DetachedTerm` instead
owns a portable immediate or one selected unique Fragment root and is consumed
by transfer, installation, sharing, or retirement. None of these types exposes
an execution word, Fragment coordinate, manifest entry, or RegionSet owner.
`RegionSetOwner::detach_term` is the sole exact-one source terminal: it
classifies immediates under the owner borrow and uses the one-root inverse
copier for compound values, then selects the unique detached root without
promoting it to shared ownership. Cardinality, source, projection, and
Fragment failures remain typed and publish no detached result.

One bounded semantic consumer may cache opaque root-relative role paths while
visiting an `OwnedTerm`, then consume the exact source through
`select_same_backing_roles`. Selection follows only those tuple, cons, flat
map, fun-environment, or native-record edges. Compound results retain the same
immutable backing through a generation-qualified private selector; immediate
results are portable. The selector returns the exact source and path batch on
every rejection, refuses persistent-map edges that would cross backing, and
exposes no path coordinate, execution word, root ID, or owner authority.
Pairing an independently backed replacement reason with a retained trace label
uses the same atomic multi-backing import batch. The one-backing cohort law
remains unchanged; the GC layer delays consuming the separate owners until its
complete holder root inventory and exact root scratch are ready.

The scheduler term lease also owns the narrow host-panic reason constructor.
It consumes sealed host bytes directly into one private
`{rust_panic, Binary}` Fragment and returns its sole root as `OwnedTerm`.
Messages through 512 bits use the inline binary layout. Larger messages retain
one exact leased binary manifest owner. This path neither creates a process
heap nor borrows a RegionSet owner, so deferred host-terminal retry can retain
the bounded host DTO until the direct build and owner-exit replacement both
succeed.

One upper GC boundary may duplicate the opaque shared owner for a deferred
Rust-host panic replacement, but it cannot inspect or rebuild the value. That
boundary reserves all exact one-role destination storage before consuming the
source and moves the original owner into the final cohort. Compound aliases,
local and external identity, and contained lifecycle owners therefore remain
properties of the same sealed backing. Resource terms remain valid local
carriers and retire once after the final cohort. Match contexts and non-values
cannot enter `OwnedTerm`, so the replacement path creates no private-term
escape or general semantic clone API.

The selected wire boundary consumes `OwnedTerm` through one doc-hidden semantic
visitor. Its balanced value stream covers every public BEAM term family while
keeping Fragment roots, manifests, execution words, and owner leases private.
Persistent HAMT values retain their exact Store ownership after detach and
visit key/value pairs in canonical BEAM order. Resource values remain valid
local carriers but receive a typed nonportable rejection at the wire consumer;
MagicRef publishes its weak reference association before visiting the ordinary
reference identity. Match contexts and non-values cannot enter an owned public
value.

The exact local Fragment manifest carriers are Binary, Resource, MagicRef, and
ordinary External `Pid`, `Port`, and `Ref` ownership. Each locus has one typed
owner and one contained terminal. Portable module activation uses a separate
private manifest limited to Binary and ordinary External identity owners. Its
complete image activation, generation-qualified value seam, ProcessHeap
literal installation, and fused literal-specific enclosing builds are
implemented under the selected feature.

A sealed Fragment stores the separate private `FragmentStorageWord`. Its local
boxed and cons edges name a one-based segment and word offset in the same
backing. It admits no process-direct address, interpreter non-value, forwarding,
uninitialized, free, or reserved state after seal. The mutable builder remains
unpublished; successful validation produces the immutable `Send + Sync`
backing. Reusing compatible bit patterns never makes `FragmentStorageWord` an
`ExecutionWord`.

The proof-only coordinate substrate fixes `SegmentId` to
`1..=268435455`, `WordOffset` to `0..=8589934591`, and `WordCount` to
`0..=8589934592`. Zero words is an empty range. `2^33` words is a complete
64 GiB segment from offset zero. Range validation uses checked arithmetic and
requires `first + len <= segment_words <= 2^33` before any later directory or
seal authority may use the coordinates.

`FragmentBackingV1` resolves roots and local edges through the full checked
`SegmentId` plus `WordOffset`. Fragment ownership, sharing, and retirement do
not depend on the old 512-segment, `2^24`-word stride. That smaller flattened
coordinate remains only a fallible historical 5c attachment view. A root that
does not fit it still resolves through canonical backing and can use the shared
lifecycle, while the attachment transition rejects it with a typed error.

The implemented C1 structural precursor is a consuming seal below the
production Fragment lifecycle. It accepts one or more unpublished segment
buffers, their exact published extents and object-start ledger, and an
immutable nonempty root table. Each root-table entry is one packed 64-bit
`FragmentRootLocation`
containing one checked `SegmentId`, `WordOffset`, and boxed-or-cons shape. A
root location is metadata rather than a `FragmentStorageWord`; it occupies no
payload slot and has no cross-type conversion. Immediate owned values remain
the `Inline(PortableImmediate)` arm and bypass Fragment construction.

Structural seal requires every initialized object to be reachable from the
root union. It preserves shared DAGs and rejects self, same-segment, and
cross-segment cycles. Capacity after a segment's published extent may remain
unused, but no initialized word or object may remain there. Initialized orphan
objects and gaps inside the published extent also fail seal. The scanner set
contains two-word cons cells, tuples with term-bearing payload fields, finite
IEEE-754 floats, canonical signed-magnitude bignums, VM-local `Ref`/`Port`/`Pid`
shells, and self-describing NativeRecord objects. Float payloads preserve exact
bits, including the distinction between positive and negative zero, and reject
infinities and NaNs. Bignums use one closed sign word and nonempty little-endian
`u64` limbs with a nonzero high limb. Zero and values in the i61 range are
rejected rather than admitted through a noncanonical boxed arm. VM-local
identity shells retain their exact validated scalar shape and source VM.
NativeRecord uses the exact `3 + 2*N` payload layout: canonical module and name
atoms, one `0` or `1` export word, ordered canonical field-name atoms, then the
ordered values. Only those final values are term-bearing children. Seal resolves
every Atom in tuple, cons, and NativeRecord value ranges through the canonical
registry without interning; it separately resolves NativeRecord module, name,
and field-name metadata without treating that metadata as graph edges. A
structurally sealed flat map or raw `HamtMap` pair carrier has an even field
count and preserves its exact alternating `key, value` enumeration. Structural
seal proves only shape and graph closure: it neither asserts semantic key order
nor accepts duplicate keys as canonical. Consumer validation supplies those
laws. The raw carrier represents no source HAMT nodes, routing hashes, cache,
or allocation policy.

The validation walk is iterative `O(S + W + E + R)`, reports exact worklist and
temporary-memory use, and copies or swizzles zero payload words. Candidate
segment IDs must form the dense one-based range `1..=S`; input order is
irrelevant because seal normalizes that range before validation. Gaps and
duplicates fail closed. The validation lookup, object metadata, colors,
adjacency, root targets, and worklist are temporary and are discarded after a
successful proof.

Slice 2 retains one private
`SealedFragmentSegment` per normalized segment. It preserves the exact extent
and original word allocation and adds a two-bit-per-word start-kind table with
the closed values none, boxed, cons, and reserved. Exact-start lookup checks
that table before the boxed header becomes the sole tuple, float, or bignum
discriminator, so an interior payload bit pattern cannot forge an object
start. Lookup and shape validation are O(1). On the supported 64-bit target,
the packed index owner is
16 bytes, one sealed segment record is 56 bytes, and index storage is exactly
`ceil(W / 4)` requested bytes per segment, including at most three padding
positions. The lifecycle consumes the proof into `FragmentBackingV1` and
revalidates every root against that retained metadata without copying or
swizzling payload words. This chooses a dense directory and compact start
index; it does not prevent a future measured sparse, paged, or hybrid
replacement.

Successful seal returns `StructuralFragmentSealSuccess`, which separates the
immutable proof from its exact 592-byte `StructuralFragmentSealReport`. The
report remains caller-owned observation and is never retained in the proof or
Fragment lifecycle. The proof retains only immutable segment records, packed
roots, words, and start metadata. The current result proves immutable local
graph structure only. It is not a real
`SealedUnique` owner and carries no VM identity, owner generation, manifest,
`RegionSetOwner`, transfer, attachment, integration, or production carrier
authority. The focused contract and evidence matrix live in the
[structural seal packet](../perf/experiments/term-fragment-structural-seal.md).

The local Fragment lifecycle now consumes only that proof without publicly
projecting or reconstructing its storage or retaining the structural report.
It joins one exact VM identity, one VM-wide nonwrapping Fragment owner
generation, and one opaque local manifest. Purpose-specific builders may
populate the exact Binary, Resource, MagicRef, or ordinary External identity
carrier families. The join proves their complete locus-to-entry bijection
before registration. A manifest from another protocol domain is retired and
rejected before registration.
`Building` and `SealedUnique` are move-only states. A consuming
`SealedUnique` owner may also cross one irreversible publication boundary into
a `SharedImmutableFragment` with ordinary safe `Arc` ownership. That owner has
no transfer, attachment, mutation, or raw projection operation. Its final drop
releases the manifest and retires one exact RAII lifecycle registration. No
Fragment generation registry or lookup table is introduced. Live backing
accounting covers requested bytes and allocation counts for sealed segment
records, retained word capacity, packed start indexes, packed roots, and the
manifest entry vector's actual capacity. It is derived from the real immutable
owners at the cold join and final retirement. The separate
`live_manifest_retained_binary_bytes` row sums the semantic retained-owner byte
charge once per manifest entry. It is not allocator storage and is not added to
physical requested totals. Aliased roots at one locus share one entry and one
charge; distinct loci retain and charge separate entries even when their
underlying allocation is shared.
The lifecycle snapshot observes the same physical Fragment row later reported
by RegionSet and is never additive to that owner total.

After generation selection and before lifecycle registration, the join moves
the complete nonempty root table into one move-only `RootGroup`. Each owned
opaque `RootId` contains a weak Fragment protocol-domain stamp, the exact
Fragment generation, and a checked nonzero ordinal. Same-domain IDs from a
different generation and equal-generation IDs from a different domain fail
before ordinal lookup. Private resolution borrows an ID and rechecks the exact
retained start and shape without a weak upgrade, allocation, lock, registry
lookup, atomic operation, or counter update. A stale ID keeps neither domain
state nor backing alive, and an ID alone grants no backing, coordinate, word,
projection, or retirement authority. The canonical backing, complete group,
manifest, and lifecycle registration retire as one private unit.

The shared owner publishes root capabilities only as a complete nonempty
batch. Each capability pairs the exact shared owner with one `RootId`, and
private construction revalidates the retained exact start and shape before
commit. Checked reserve, invalid-root, accounting-exhaustion, and deterministic
partial-construction failures drop the private prefix and leave the borrowed
shared owner authoritative. The returned vector is the checked allocation, so
commit needs no second allocation. On the supported 64-bit target, a shared
owner is 8 bytes, one shared root capability is 32 bytes, and its move-only
batch is 24 bytes. Focused final-drop evidence releases the last root while the
Fragment admission mutex is held. Retirement does not reacquire that lock. The
empty-manifest test path has no carrier to release. Binary and Resource
carriers use a contained non-unwinding owner shell, while a MagicRef carrier's
opaque program uses the central `MagicPayload` terminal firewall. This closes
private Fragment shared ownership. The selected `ProcessHeap` consumes it only
through the complete-root lower coordinators. Public builders, remaining
durable-holder producers, and deferred term families stay open for the direct
5b cutover.

The feature-gated term kernel also contains one private 5b heap-copy
transaction for the closed portable-immediate, tuple, cons, finite-float,
canonical-bignum, VM-local and ordinary External `Ref`/`Port`/`Pid`, dormant
Fun, self-describing `NativeRecord`, structurally sealed flat-map and
topology-neutral raw-HAMT pair carriers, and validated Binary/BitBinary,
Resource, and MagicRef cohort. It consumes a
separate move-only heap-copy transit and copies the Fragment into a complete
replacement B5 allocation. Inline binaries become direct windows with no cold
owner. A
joined leased locus becomes a direct window plus one fresh qualified B5
support slot whose immutable owner is reacquired with `clone_exact`. Aliased
roots at one locus share that placement, while distinct loci over one retained
root receive distinct slots and charges. Each Resource shell joins its exact
manifest locus before cloning the
`ResourceRef` into one fresh cold `0x87` descriptor and qualified `INITIAL`
slot. Resource roots at one locus share that Arc edge, while pointer-equal
owners at distinct loci receive distinct slots. Open or closed state and type
identity remain exact, and neither rollback nor retirement invokes explicit
close. Each joined MagicRef locus becomes one fresh cold `0x84` descriptor and
qualified `INITIAL` slot. It preserves the exact Internal or External `Ref`
shell and complete `MagicPayload`, including any optional save hook, without
invoking save or recovery. Same-locus aliases share one descriptor, while
distinct equal shells remain distinct loci. The source manifest stays
authoritative through candidate validation and every pre-swap failure. The
shared map scheduler validates every reachable flat-map key, rejects exact
duplicates, and returns an ownerless pair-index schedule. The copy emits one
`ResidentFlatMapDescriptor` of any checked size with alternating children in
semantic key order and the historical `CanonicalAtBuild` tag. Ordinary stopped
relocation preserves the existing children and order tag; it does not sort
again. External MagicRef values remain copyable, while an external MagicRef key
rejects before publication because it has no admitted ordering provenance. The
schedule and every planning buffer are fallible, accounted, and dropped before
the transaction returns. The
transaction rewrites the explicitly supplied existing and exported root
cohorts, and publishes through the existing owner-handle replacement. Repeated roots and
shared descendants preserve their locus identity. Rejection, cancellation,
receiver loss, allocation failure, and unwind retire the Fragment once while
leaving the destination owner and supplied roots exact. This path uses no 5c
attachment candidate, coordinate, claim, guard, receipt, or slot authority.
Historical 5c transfer and attachment still reject a nonempty manifest before
minting their authority. The selected `ProcessHeap` Fragment installer is the
first real consumer of this heap-copy path. It prepares the scheduler's
complete root inventory and exact source before entering the transaction, then
settles rewritten roots and virtual-heap accounting after commit. Heap-copy
rejection subtype counters remain test-only telemetry, while the existing
generic transfer and admission totals remain lifecycle-wide.

Local identity Fragment payloads store only their checked numeric shell. Ref
payloads retain their exact one-to-five-word length, including ordinary
shells, three-word marker fallbacks, and valid five-word pid-reference aliases.
Materialization binds the shell to the Fragment's exact source VM only after
same-VM destination admission, so node and creation continue to follow that
live VM identity. Ordinary External `Ref`, `Port`, and `Pid` identities use one
reserved tagged shell joined to an exact same-locus Fragment-manifest owner.
Store semantics borrow only canonical scalar metadata. B5 copy clones the
whole wrapper during operation-scoped planning and holds it through placement
or rollback. Copy, relocation, collection, rollback, and retirement preserve
one exact node-incarnation lease. External provenance inside the owner-bearing
MagicRef family follows the separate MagicRef law above and remains invalid as
a Store key.

The inactive B5 owner nevertheless closes the private physical MagicRef record
itself. One private cold `0x84` descriptor retains an exact `Ref` plus its
complete `MagicPayload`, including any optional save hook. Internal references
must belong to the exact B5 VM; External references retain their existing
incarnation lease and provenance, even when their node and creation equal the
current VM. The descriptor accepts every one-to-five-word shell admitted by
the public MagicRef constructor, not only OTP's canonical three-word magic
shape. Growth, collection, rollback, and terminal retirement preserve the
shell and payload without invoking save or recovery. Central `MagicPayload`
retirement contains a hostile final opaque-program destructor, so B5's generic
incident channels stay reserved for failures outside that payload. The private
Fragment manifest and heap-copy transaction retain the complete owner. A
second restricted join lets `PersistentMapStore` copy only the numeric shell
of an exact same-VM Internal MagicRef into its existing reference semantics.
The Store never receives `Ref` or `MagicPayload`, invokes no save or recovery,
and retains the payload only through the existing Fragment manifest. External
MagicRef provenance rejects during complete semantic validation before
hashing, comparison, or publication. The legacy Fragment source remains
test-only. Selected counters use this descriptor as a complete production
MagicRef holder with its existing scan, relocation, collection, rollback, and
retirement authority; other holder families and general root integration stay
open. This adds no new 5c or public constructor authority.

The NativeRecord Fragment shape stores the exact payload
`[module, name, exported, field_names..., values...]`, with checked extent
`3 + 2*N`. Module, name, and ordered field names resolve to canonical atom
identities during structural seal. Export is exactly zero or one. Only the
final `N` values are term children. Duplicate field names and definition order
are preserved. Value aliases use full Fragment loci, while self, same-segment,
and cross-segment cycles remain rejected by the iterative structural graph
law. Copying builds the existing B5 resident NativeRecord descriptor off-side;
the empty manifest gains no definition or external lease. The private
`PersistentMapStore` now admits this shell through a sealed projection whose
module, name, export flag, arity, all field names, and then all values follow
pinned OTP 29 ordering. Field-name and value lookup are O(1) after seal, only
the values enter the iterative graph walk, and a still-deferred descendant
rejects the complete candidate without publication.

The private store can also materialize one caller-owned sequence in exact BEAM
key order, but only through `PersistentMapScope` for the store's VM. It borrows
the immutable HAMT entries, follows retained Flat ordinals or stably sorts a
HAMT schedule with one fallible semantic workspace, and reserves every input,
index, scratch, and output buffer before cloning each key and value root once.
The result owns only root pairs.
It is neither a store cache nor the default cursor, and it survives source
replacement, removal, and retirement until its caller drops it. Its detached
report separates the retained 24-byte vector control, 80-byte row payload, and
Fragment, nested-Store, or portable-atom edges from transient reference, index,
merge-scratch, and semantic-workspace capacity. Allocator headers, hash-table
buckets, and RSS remain typed unavailable. Root clone accounting splits the
one key and one value clone per row, then classifies each edge by Fragment,
nested Store, portable atom, or inert immediate. This is private prerequisite
evidence, not
a public map-ordering, ETF, formatting, cross-VM, or production-holder adapter.

The same VM-bound scope also compares two Stores without cloning roots. One
shared borrowed-order authority reserves both entry-reference and index
schedules, reuses one merge scratch buffer when dynamic ordering needs it, and
drives one fallible semantic workspace. Comparison rejects a foreign right
Store before observing lengths, orders unequal sizes without allocation, then
compares each representation-owned key sequence before corresponding values.
The result contains only `Ordering`
and a detached report. The report separates all five transient vector
capacities and semantic work while recording zero retained known heap payload
bytes, Store or VM edges, and root or owner clones. The detached scalar report
itself remains ordinary inline return state. Allocator headers, hash-table
bucket and control storage, and RSS remain typed unavailable. This is DREAM's
exact map total order over the
closed admitted universe. It follows the pinned OTP 29 size, keys, then values
operator law, but does not claim OTP exact-mode `cmp_term/2`'s flat-map
atom-index shortcut. No comparison schedule or result is cached.

Slice 5c may still select an attachment schema later, but it must do so from
fresh evidence. The historical Slice-4 attachment transaction is deleted,
along with its destination admission, pre-install candidate, publication
guard, cold attachment directory, and attached capability and projection.
Repository history retains it. Nothing in this crate now reserves an owner
slot, mints an attachment receipt, or exposes an attached projection.
The historical expanded physical-placement tournament selected nothing.
Boxing the 128-byte semantic prototype exceeds the empty-byte bound; lazily
boxing its components exceeds placement allocations and path depth. A safe
40-byte core with a 16-byte generation-and-epoch marker layout and three fixed
backing boxes passes every numeric bound, but its fixed capacity cannot
represent arbitrary BEAM objects. Boxed chains lose bounded depth and O(1)
owner lookup. ADR 0049 used the completed comparison to select B5. The rejected
B4 implementation, selector and report vocabulary, raw tournament, and
evidence feature are deleted. Repository history retains that comparison; the
maintained proof surface is now the selected B5 module below.

The private selected `execution_word/region_set/storage.rs` module now contains
the production-shaped B5 precursor and the sole type named `RegionSetOwner`.
The move-only owner is exactly eight bytes with eight-byte alignment. Its empty
allocation is the exact 32-byte B5 header, whose real publication marker now
drives the scheduler's higher-ranked root admission. Direct admission validates
an exact indexed B5 object start, and cold admission validates the complete
qualified descriptor locus and payload. Term-domain, allocation, and fixed
empty-layout failures remain distinct and occur before the callback. The older 128-byte Slice-4 attachment carrier is deleted; repository history
retains it, and no attachment carrier can enter B5 admission or collection.

The selected owner closes checked fresh-owner layout
and one-allocation construction, exact initialized-prefix rollback,
provenance-derived direct and qualified cold-record projection, retained
deallocation layout, checked spare capacity, and exactly-once close,
exhaustion, and drop terminals. It also closes consuming stopped growth and
pre-swap rollback for tuple and cons direct objects plus exact typed big-int,
float, ref, Fun, port, resource, pid, flat-map, and native-record descriptors.
The descriptor codes match `owner-descriptor-v1`; identity records retain
their exact VM or external-node lease. The private `0x87` resource record owns
one exact `ResourceRef` Arc identity and never invokes explicit close during
relocation or retirement. A prepublication guard contains hostile final resource drops
until the record enters the existing draft and retirement guards. Flat-map
and native-record records expose every resident child. The private `0x85` Fun
record is 136 bytes with eight-byte alignment. Together with its 16-byte cold
slot it requests a 152-byte record extent, excluding its separately allocated
ordered environment. Exact layout tests and Fragment-copy planning account for
that record and the source and destination environment allocations; container
buckets, allocator headers, and RSS remain explicitly unavailable. A detached
`0x8b` HAMT
record owns one exact
`Arc<PersistentMapStore>` and no execution-word children. The binary
prerequisite captures a private immutable `BinaryOwnerLease` from every real
`BinaryStorage` form. Its qualified cold slot remains owner-local lease
identity, independent of payload or retained-root identity. Ordinary and
repacked values through 512 bits remain inline. An exact whole small
native-resource Binary or frozen Writable can retain its required owner;
small derived views still copy inline. Larger windows may select a checked
subrange. The selected binary-match range builder consumes a move-only
`PreparedResidentBinaryMatchSource`. A derived value through 512 bits becomes
independent inline storage. Above that threshold, an aligned whole-byte or
partial-bit range clones the checked lease window. An unaligned whole-byte
range instead copies its significant bits into a fallibly allocated,
offset-zero `ThinArc` payload whose header retains the original immutable root
and exact retained-byte charge. A lease created from prepared bytes retains
that prepared allocation as its root. Repacking an already repacked source
copies its root header rather than retaining the intermediate canonical
buffer, so nested repacks flatten to the original root. This keeps every B5
Binary byte-aligned while relocation and final release remain ordinary lease
and collector operations. Writable capture freezes a retained-byte charge from
its Untouched or Used pin-apparent state without recomputing from later `Arc`
counts, while canonical accessible bytes remain separate from physical
retained capacity.
Repacked values over Writable preserve a migration-only root identity and
charge snapshot but remain derived and unforced. The physical allocation may
remain larger, and mutable alias-cohort or shrink authority remains open.
Direct binary and bit-binary windows name that slot, and a typed match-context
record exposes its exact source window and cursor. A bounded nonrecursive scan
charges one reachable qualified lease once, charges distinct lease slots over
one payload or retained allocation separately, and preserves that slot
bijection during relocation. Checked
traversal, allocation, and accounting overflow fail as typed errors without
changing the source authority. Relocation clones the closed binary lease by
source slot, so rollback and commit retain the same allocation and final drop
authority without an opaque owner.

Owner-joined term refs may nest two scoped binary-window callbacks while both
views remain in the same lexical owner borrow. This covers same-root and mixed
inline and leased windows without exposing either backing. The projection API
makes no allocation guarantee: direct leased storage preserves its pointer,
while inline representation remains free to use bounded local materialization.

The same exhaustive traversal now drives a private consuming stopped
collection over the already admitted B5 universe. It marks exact young and old
object starts and cold descriptor slots, validates every family, coordinate,
generation, child, alias, and binary-window lease, and selects both direct and
cold survivors from those marks. The replacement keeps the source young and
old section identities and capacities while compacting each live prefix; it
does not select promotion, remembered-set, resizing, or shrink policy. All
fallible planning, descriptor-generation advance, layout, and reservation work
precedes payload cloning where the current representation permits. A complete
candidate is retraced before the sole handle swap. Success returns only the
rewritten roots and replacement owner. Every typed failure returns the
byte-identical original owner and roots. Candidate clones retire without
touching the source; after commit, unreachable descriptor payloads and the old
allocation retire exactly once. The binary-vheap projection uses this one
traversal law rather than a second binary-only graph walker.

`RegionSetCollectionRootRange` adds exact attribution for one validated
contiguous subrange of that complete mutable root view. The collector rejects
an overflowing or out-of-bounds range before withdrawing the owner. It first
extends one mark state through the ordinary prefix and suffix roots and
snapshots their young and old direct-word and binary-payload totals. It then
extends that same state through the selected range and reports the cumulative
difference. Graphs already marked from ordinary roots are therefore not
exclusive to the selected range. For a minor collection, implicit old-space
roots join the same state only after the attribution snapshot, so their
retention cannot erase an otherwise exclusive old-space delta. The selected
scheduler uses this contract for the contiguous queued-message and live
sequence-trace-label roots; the range changes accounting, not physical
representation or collection reachability.

The exhaustive family table now admits the private resource, MagicRef, and Fun
descriptors, binary windows over private immutable Ordinary, NativeResource,
frozen Writable, and Repacked owners, match contexts, and sealed raw `HamtMap`
pair carriers. Fragment flat-map and raw-HAMT enumerations both normalize to
the canonical `ResidentFlatMapDescriptor`; the detached physical
`HamtDescriptor` remains the separate Store owner. The
admitted transaction validates every root and interior reference, rewrites
mixed cycles and DAG aliases from replacement provenance without recursive
traversal, preserves owner and descriptor generations, advances the
owner-local nonwrapping publication revision, and commits with one owner-handle
replacement only after complete candidate validation. The source owner and
original roots remain authoritative on every failure. The
selected `ProcessHeap` reaches this transaction only through its exact
`ProcessTermScope` coordinators. It still exposes no raw or public constructor,
owner selector, or default-runtime adapter.

Replacement and terminal retirement use one private allocation-free B5
retirement plan. It advances a progress cursor before independently containing
each descriptor and header destructor, forgets a caught panic payload, and
still deallocates the old allocation exactly once. A committed replacement
therefore keeps its returned owner and roots even when an unreachable old
descriptor destructor panics. The returned private incident identifies that
contained terminal event; it never converts a completed owner swap into a
failure.
Fresh arbitrary-input graph admission remains open: the current private build
surface does not establish unrestricted graph closure, so collection success
proves only the already admitted physical universe. The remaining deferred
families, upper cross-owner publishers, complete holder inventory, and final
density, allocator, and workload evidence also remain open. The selected
`ProcessHeap` owns the five binary virtual-heap policy words as one private
value and settles each typed lower install report by replacing that whole
value. RegionSet's `RegionSetFragmentInstallVHeapBase` and
`RegionSetFragmentInstallReport` carry only the two physical young and old
usage totals. They do not own, preserve, or reconstruct the process's two
limits or floor. Every upper producer terminal remains part of the integrated
cutover.

The policy result rejects an ADR 0009 representation fork because no safe
physical fallback satisfies the production structural bounds. ADR 0049
supersedes ADR 0046's temporary evidence authorization, selects B5, and removes
the rejected B4 implementation and tournament surface. B5's mandatory Miri,
property, fault, allocator, density, relocation, projection, and workload
matrix must still close. ADR 0009 remains unchanged for swappable algorithms
over the accepted canonical representation.

A deferred family stores resident children only in `ResidentChildren`, whose
boxed inert execution-word slice exposes every mutable slot exactly once from
the `RegionSetOwner` descriptor registry under its thread-bound mutation
authority.
Fragment and literal descriptors instead use `ImmutableChildren`, whose exact
immutable ranges contain no `ExecutionWord` and inherit the transfer law of
their recorded owner. A family may separate those descriptor structs or use a
private generic over child ownership, but no owning enum may combine their
access laws. A range cannot name another owner, recover one globally, or
survive its owner. A descriptor may not contain `Term`, `OffHeapTerm`, `Any`,
or a raw process pointer.

The private Fun descriptor owns only logical value metadata, optional
normalized same-VM creator provenance, and environment words in order. It owns
no callable-generation lease, loaded code module owner, native binding,
artifact, cache, or lookup capability. Structurally sealed local and external
Fragment Funs use the same value law in `PersistentMapStore` and copy into the
private `0x85` resident descriptor. Flat-map and native-record descriptors
likewise own family metadata plus one ordered resident or immutable child owner:
alternating map key and value order or record definition order. A detached
`HamtDescriptor` owns an `Arc<PersistentMapStore>`. The term-layer map-update
kernel can also build an unpublished purpose-private Hybrid descriptor from
that immutable Store base, a semantic plan, and a resident origin overlay.
Each overlay token is traced through a separate `ResidentMapOriginDescriptor`
containing the shallow key and value execution words. Relocation rewrites those
tokens, and reachability, binary-vheap census, consuming drop, and collection
deduplicate the overlay and origin graph. Selected map updates may publish this
Hybrid representation. The same stopped point transaction admits key-only
deletion: a Flat map copies its bounded child slice, while a Hybrid map removes
one selected base or overlay entry through a persistent path copy. An absent
key preserves the original map root. Each changed result joins the complete
root inventory and publishes its binary virtual-heap totals with the owner
swap. A 33-entry Hybrid map may retain its HAMT descriptor after deletion to
32 entries; the semantic size and surviving associations are exact, while
physical demotion remains a reversible layout choice. Ordinary lexical pair
and hash operations retain their
resident operands and any admitted Hybrid descendants in one process-owned
holder while the shared bounded semantic schedule merges the immutable base
and current overlay. Collection rewrites those roots and refreshes the
schedule's publication-relative bindings without replaying completed work.

An exact map-update collision query can compare an incoming resident Small,
Atom, or Nil key with a qualified immediate Hybrid overlay origin under the
current route receipt. It charges one semantic work unit without admitting a
redundant resident semantic root; compound keys retain the bounded workspace.

The ordered Hybrid schedule inserts each entry by binary search over its
sorted prefix. Each comparison uses the exact rooted `TotalOrder` relation;
after the position is known, the owner rotates only source-free schedule
entries. Duplicate keys still reject the source, and collection retains the
search bounds and pending semantic task.
For representation-order key snapshots, the semantic workspace proves when
the just-emitted overlay key is a scalar at the sole tail role. After its cons
commits, the workspace forgets that entry's role so the holder can release the
now-redundant root. Object keys and association snapshots retain their roots.
For an immediate-only changed Hybrid point, the owner stages the result and
origin records in reserved coallocated tail space, then publishes their slots
and complete root after fallible checks. Targeted source projection avoids a
full cold-directory walk on each point, and the process holder's exact
binary-vheap baseline is valid because this route changes no binary lease.
The stopped point transaction resolves a selected overlay origin pair once
for its no-op and binary-lease proofs. The immutable HAMT route does not need
to be probed again merely to select its bounded ordinal; the prepared
replacement or removal still revalidates the exact candidate before commit.
Exhausted reserve or a non-immediate point uses complete-owner relocation.
Published list-cell projection also validates its source and both children
against their exact owner loci in one borrowed B5 view. It updates neither
destination until all checks pass, and does not rebuild the unrelated cold
descriptor directory for each cons cell.
Under `PersistentMapScope`, detached keys, values, schedules, and cursors
contain only portable immediate roots, sealed Fragment roots, opaque direct
nested Store roots, routing hashes, or stable positions. They never contain an
owning term, execution word, or process borrow. Node layout, fanout, and
routing-hash details remain private and reversible. A persistent key and its
independently replaceable value use independently retireable Fragment
backings, manifests, or nested Store edges. Retaining a stored key after update
cannot pin the replaced value graph. Multi-root Fragment storage uses opaque
`RootId` values in one move-only `RootGroup` and is allowed only within one
semantic lifetime unit whose roots retire together. A group cannot span
backings or split retirement. The persistent-term point boundary is the
purpose-specific exception: its ordered key and value roles may share one
qualified backing because the table admits and retires the pair as one cohort.
Sharing across independently replaceable entries still requires a partitioned
backing authority.

The private store now implements that boundary for the closed admitted root
universe. `PortableImmediate` admits only canonical i61 integers, canonical
`erly-symbols` atoms without a packed VM index, and nil. A compound
Fragment-backed `PersistentRoot` can be minted only by consuming one complete
`SharedFragmentRootGroup` and selecting one semantic root. A separate private
constructor consumes one same-VM Store into an opaque direct nested-map root;
the Fragment arm may contain structurally sealed flat-map and topology-neutral
raw-HAMT pair carriers at any admitted depth. Store admission binds roots to one
exact `VmIdentityDomain`, requires
sole Fragment-backing ownership where
applicable, and rejects one backing shared by independently replaceable key and
value units before publication. The shared private 16-way OTP-shaped HAMT
kernel path-copies immutable nodes. Changed-value replacement installs the
whole incoming key and value pair, while old and new values retire
independently. Removal releases each versioned edge once. Final nested-Store
retirement uses one safe consuming HAMT worklist, `Arc::into_inner`, and
contained descendant destructors, so deep last-owner chains do not recurse.
The owning cursor uses a fixed 17-frame HAMT route plus a checked 21-frame
fixed-fanout collision path and no O(n) entry snapshot.

Selected HAMT key and value snapshots append an inline element as one direct
cons in reserved young space after validating the published map, complete
roots, accumulator, and vacant tail. The new list root publishes with the
young length; old aliases and the binary-vheap totals stay unchanged. A full
root-rewriting transaction remains the fallback for imported elements, pair
tuples, and exhausted direct capacity. Snapshot replacement grows young
capacity geometrically so an ordinary map walk does not relocate the complete
heap for each inline element.
Resident key and value entries use the same direct cons boundary with the
item and accumulator still rooted in the caller's complete inventory. If the
young tail is full, stopped geometric growth rewrites that inventory once
before appending. Failure before growth publication leaves the old owner and
roots intact; the cons becomes visible only after both words and start marks
are complete.

The 64-bit layouts are 24 bytes for `PortableImmediate`, 32 bytes for the
Fragment capability, 40 bytes for `PersistentRoot`, 88 bytes for a direct-root
entry, 16 bytes for a child, 48 bytes for the store, and 968 bytes for the
owning cursor. The Store includes one representation lineage: retained Flat
physical ordinals or a zero-allocation dynamic HAMT marker. Store observations
separate that lineage allocation, HAMT `Arc` edges, the VM-domain edge,
Fragment-backing edges, portable-atom edges, child and collision slices, and
Fragment requested storage. Transitive observation deduplicates Store,
physical HAMT allocation, and Fragment identities across nested versions while
counting independent manifest leases separately. It reports three
identity-table controls, one borrowed Store-worklist control, their
capacity-backed payload, and the 2,448-byte physical walker separately.
Semantic observations record visits,
mixer work, stack and hash-table peak lengths and capacities, transient nested
Store edge clones, and the known payload lower bound. Hash-table bucket and
control allocation, allocator headers, and RSS remain typed unavailable. Fault,
property, optimized,
strict-provenance Miri, UI, pinned-OTP vector, and lifecycle evidence cover the
private precursor.

The private B5 join stores one HAMT Store `Arc`, one semantic-authority edge,
one resident-origin-overlay edge, and one owner-local binary-lease generation
in an exact 40-byte record. Fresh descriptors start Young, while stopped
relocation and collection preserve the recorded generation. Build validates
exact VM provenance, input order, and the Store's fallible neutral binary-lease
census before candidate publication-revision derivation or any raw B5
allocation attempt.
Qualified projection revalidates owner generation, scope epoch, slot
generation, kind, record locus, and VM. Raw B5 requested bytes exclude the
detached store allocation; descriptor observation reports the one known
48-byte store payload, generation, the Store and representation-specific
forest-or-plan and semantic Store edges, plus the Hybrid overlay and origin
topology. It leaves `Arc` headers, allocator headers, and RSS typed unavailable.
For a published owner, shallow root admission checks the current marker and
only the referenced direct coordinate or cold slot. Relocation and collection
still reconstruct the complete descriptor directory before moving the owner.
Borrowed owner-term projection applies the same exact-locus check to each
selected child; it does not reopen unrelated cold slots during a list walk or
another repeated read of the published owner.

The current closed root universe also admits validated Binary and BitBinary
windows. Its bit-only semantic view exposes kind, significant length, and
indexed chunks without exposing a binary owner, storage, lease identity,
recovery, or materialization capability. Equality, ordering, and private
routing hash are independent of inline versus leased representation, offset,
and retained backing shape. A neutral Store census visits every complete
retained Fragment manifest, including unselected binary siblings, and sums
each distinct manifest lease using the B5 per-lease word-floor law. The HAMT
descriptor alone owns Young or Old generation policy. Fresh build preflights
the fallible census; traversal-bound validation checks it without charging;
the reachable trace folds it once per reachable descriptor. Alias roots reach
one descriptor and charge once, while two descriptor slots over one Store
charge twice. Build, relocation, and collection fault matrices,
strict-provenance Miri, randomized alias schedules, Fragment final-drop probes,
optimized tests, and UI evidence cover this physical join.
The selected `ProcessHeap` can receive this representation through its
complete-root Fragment and owned-value coordinators. No 5c attachment, public
constructor, current-`Term` production adapter, or production
`HamtMapStorage` source adapter consumes it.

Strict-provenance Miri covers the new Fragment, store, path-copy, observation,
rollback, and teardown paths. The test-only current-`Term` adapter runs in the
ordinary and optimized matrices instead: projecting an ADR 0013 legacy cons
still crosses that representation's pre-existing exposed-address recovery,
which strict Miri rejects before reaching this adapter. This exception grants
no production adapter and weakens none of the new store's provenance coverage.

The implemented iterative semantic seam supplies `=:=` equality and one
private equality-consistent routing hash for small integers, canonical boxed
bignums, exact finite-float bits, canonical atoms, same-VM local identities,
manifest-joined ordinary External identities, legacy resources, binaries, bit
binaries, nil, tuples, native records, and cons
cells, plus structurally sealed Fragment flat-map and raw-HAMT pair carriers
and direct same-VM nested Stores at map rank. One map engine discovers all
three representations at every admitted graph depth. Flat Store versions use
their retained physical-order lineage, HAMT versions derive current semantic
key order, and Fragment maps prepare one transient sorted schedule. Comparison
and materialization apply size, every selected key, then every value without
recursively calling whole-Store operations. Map routing hash folds pair digests
independently of every representation order. Fragment physical pair order is
never semantic authority.
An opaque Hamt marker in a Fragment resolves through its exact manifest-backed
same-VM Store before plan validation, hashing, comparison, lookup, removal, or
snapshot work. The same override applies when the marker is nested beneath a
tuple or structural flat map. A detached persistent-term cohort can therefore
reconstruct a resident Hybrid as an immutable Fragment without flattening the
map or treating its carrier metadata as structural fields.
Operation-scoped Store and Fragment edge clones, ownerless schedules, and every
workspace capacity are reported. Point operations clear all logical edges,
schedules, tasks, and table contents on success or error while reusable vector
and table capacity remains workspace-owned. Within one bulk transaction only,
preparation retains schedules and validated no-map sentinels reachable from
selected stored keys through the no-growth latch, prunes duplicate-loser and
value-only backings, reserves the complete two-key union, and clears retained
schedules at the bulk terminal. The immutable Flat lineage is separately
accounted semantic state, not a recomputable cache or root owner. No transient
owner edge or schedule survives a transaction. Safe construction is immutable and
consuming, so a cyclic Store graph cannot be constructed through this API. It
uses typed
root, borrowed object-header metadata, and indexed value projection rather
than assuming contiguous Fragment fields. A manifest-aware opaque resource
projection exposes only pointer equality and address. The Store neither clones
nor closes the `ResourceRef`, and the existing Fragment manifest remains the
sole Store-retained `ResourceRef` owner edge.
Record metadata compares lexically by canonical atom name in definition order,
not by packed atom index, and all field names precede all values. A small arm
outside i61, a boxed bignum whose value fits the i61 arm, every nonfinite float,
and every still-deferred record descendant fail the typed semantic boundary.
Signed-zero bits remain distinct. The routing hash does not reuse `phash` or
`phash2`, whose portable float hash intentionally canonicalizes signed zero.

`PersistentRoot` is the sole production adapter for Store-root admission. It
projects selected finite floats, canonical bignums, same-VM local identity
shells, manifest-joined ordinary External identity shells, joined local
MagicRef shells, joined legacy resource identities, and validated binary windows,
including admitted descendants anywhere in the selected Fragment DAG, without
allocating or creating a second owner. Its direct nested-map arm projects only
the private opaque Store edge. The root sibling may clone that opaque edge only
for root ownership and may test its VM and storage identity; the semantic
workspace temporarily clones and accounts operation edges inside the Store
module. The nested-root bridge exposes no raw Store, `Arc`,
semantic-operation clone, lease, owner, or cache capability to the root sibling
or its callers. The detached B5 descriptor's existing Store `Arc` ownership is
separate. The borrow-only `FragmentHeapCopySource` is the second restricted
semantic consumer and feeds only the copy policy of the shared map schedule
before B5 rebuild. It retains no Store, semantic owner edge, or schedule. The binary view
supplies only kind, significant length, and indexed chunks; it grants no owner
or storage capability. The bignum view
revalidates one sign
and a little-endian `u64` limb stream across both Fragment and `NumBigInt`
sources before equality or routing. Local references normalize trailing zero
words and compare the remaining words from high to low; ports compare by id,
and pids compare serial then id. Test-only exact-VM current-`Term` and
independent typed adapters prove representation-neutral equality and hashing
over the implemented scalar and compound families, including retained local
and MagicRef identities after VM terminalization, independently owned records,
nested records, and shared or duplicated record-value DAGs. Ordering follows
the immutable Store version's representation lineage after identity
activation: Flat versions retain physical order while HAMT versions derive
current semantic order. The same engine covers arbitrary Fragment map pair
order and direct-Store versus Fragment-map semantics. Ordinary External provenance remains owned by the exact Fragment
manifest and is never reconstructed by Store semantics. External MagicRef provenance rejects
during complete semantic validation before hashing, comparison, or
publication, and foreign-VM roots reject before semantic work. Legacy Resource
and MagicRef Fragment construction remains test-only and inactive. Selected
counters now construct and project a complete local production B5 MagicRef
vertical; generic Resource and the remaining MagicRef holder and root
integrations remain open. The production `HamtMapStorage`
source-node adapter and holder cutover, production current-`Term` and
scoped-execution adapters, public and production observable ordering,
production retained-map input adapters, public hashes, and cross-VM rebuilding
remain open.
Routing hash seeds and node layout are store-private and rebuildable. Every
hash collision exact-compares keys.

Bulk construction caps the known payload of its prepared pair-comparison
workspace at 64 MiB and returns a typed `SemanticWorkspaceLimit` before
candidate owner allocation. Fewer than two selected keys require no pair
workspace. Otherwise, for distinct selected keys i and j with object counts
Ni and Nj and maximum object arities Ai and Aj, preparation bounds pair visits
by the maximum Ni times Nj and task slots by one plus the maximum Ni times Nj
times min(Ai, Aj). Nested-map signatures additionally reserve the complete
two-key union of Store, entry, dependency, sorted-order, hash, and pair buffers
before growth is disabled. Values and duplicate losers do not enter that
comparison census. Hash-table buckets, control bytes, allocator
headers, and allocator spare capacity are unavailable and excluded, so this is
not an RSS or total-allocation cap.

Point operations probe a borrowed scoped key without Fragment allocation. A
changed existing-key put installs the whole incoming key and value pair. An
exact same-storage value reuses the exact HAMT root and returns the incoming
pair unused. An absent-key put converts key and value into independently
retireable backings and acquires leases before atomic publication. Bulk source
construction keeps the rightmost strict-key pair, merge
makes the right-hand value win, ETF rejects exact duplicates, and
`update_existing` raises the OTP `badkey` exception without publication when
absent. Cross-VM transfer
reclassifies identities, reacquires leases, recomputes hashes and ordering,
and rejects exact-key collapse before publishing the rebuilt store.

Public Rust ownership stays separate from representation. The current selected
resident read surface is `RegionSetTermRef`, lent only by a higher-ranked
`ProcessTermScope` callback. It exposes scalar and purpose-specific child
projection without a raw word, owner, storage address, or escaping borrow.
`PreparedTermBuildPlan` is constructed without a heap borrow, then resolved
and installed only through `ProcessTermScope::prepare_term_build`. A general
public `TermScope`, `TermRef`, or `BifArgs` boundary remains outside this lower
checkpoint. The selected builder admits external funs and wire-decoded local
funs as value-only nodes, including the local environment and complete wire
identity metadata. It does not grant callable authority. Local invocation must
still qualify that metadata against one exact callable activated generation
before code entry.

`OwnedTerm` is exactly a portable small integer, atom, or nil, or one shared
sealed Fragment root. Every compound or boxed owner is Fragment-backed, with
external values retained through its manifest. Cloning explicitly shares the
immutable backing. `DetachedTerm` is move-only and carries the corresponding
portable immediate or one selected unique Fragment root. A consuming promotion
may publish that root as `OwnedTerm`. Neither owner exposes an execution word,
raw Fragment root, or manifest authority.

The selected process-message detach transaction also classifies an exact
`{io_reply, ReplyAs, Reply}` while `Reply` is still a lexical
`RegionSetTermRef`. It records only whether the body is a positive integer and
detaches the body through the same cohort. This purpose-specific observation
covers small and big integers without adding a view to `DetachedTerm` or
`OwnedTerm`.

The process coordinator can detach one resident value or an ordered cohort.
Compound cohort roles enter one root-batch copy, preserve cross-role aliases,
and share one immutable backing. The persistent-term coordinator uses the
operation-derived role order `[key]` or `[key, value]`; it never detaches an
unused `get/2` default. A suspended detach remains a mutable-root provider,
including its live Hybrid entry and semantic descendants, until one complete
`OwnedTermCohort` is sealed. It also supplies owner-minted nil, non-value,
small, and atom words, and can unpack one opaque newly built tuple into a fixed
unpublished output cohort before caller-visible publication.

Slice 5b completes the canonical `fragment-v1` build, seal, unique and explicit
shared ownership, transfer, heap-copy installation, cancellation,
exactly-once manifest release, retirement, and pre-publication failure
terminals required by every reachable durable holder. It atomically converts
the resident mailbox schema, but runtime and public installation construct only
its heap value and cannot mint or use `AttachedFragment`. If Slice 5c selects
attachment, it extends the complete major or explicit full trace with typed
quiescence, receiver-exit cleanup, attachment retirement and reuse, fresh
current-main layout, and density evidence. Any selected attachment must extend
the neutral `DescriptorSlotGeneration` qualification and publish complete
occupancy before minting a handle. Nested projection would follow that
backing's local segment directory; it performs no global owner lookup. Exact
literals, public `OwnedTerm` values, call Fragments, and every message, thread,
scheduler, VM, timer, distribution, ETF, ETS, persistent-term, native-inbox,
socket, resource, configuration, and other durable boundary cannot fall back
to graph-shaped `OffHeapTerm`. Slice 5b also supplies the exhaustive
`DetachedTerm` process message, signal, cross-scheduler, and fiber multi-call
boundary; exact owned fiber eval and trap/native completion; and process-owned
mailbox resume recipes. C2 reuses only these already-correct carriers to select
sharing, integration, adoption, chunking, and placement policy.

Selection evidence accounts separately for descriptor registries and child
storage; persistent HAMT nodes, root handles, Fragment backings, caches,
bounded cursors, ordered materializations, and `Arc` operations; queued
detached carriers and possible future attachment tables; and resume-recipe
state under large nested maps and deep signal or mailbox backlogs. The
historical
[resident-mailbox layout packet](../perf/experiments/term-resident-mailbox-layout.md)
measured an old direct two-arm candidate at 16 bytes and its old complete
common entry at 32 bytes on a pinned toolchain. It is 5c candidate evidence
only. It selects no current schema, size bound, locator, generation, or
indirection budget. Slice 5c must rerun the packet against current main before
making any such decision.

This crate owns the canonical coallocated B5 `RegionSetOwner` and projection
core. In 5b each occupied cold descriptor slot contains one complete qualified
payload under `DescriptorSlotGeneration`. The core validates owner generation,
scope epoch, slot generation, payload kind, range, alignment, exact object
start, and boxed or cons kind in owner-local O(1) work. A reference carries no
receipt or ownership. Its private stopped transaction supplies collection
mechanics only for the already admitted universe; it does not select heap
growth, promotion, resizing, scheduling, or mailbox policy. Object-start
metadata, block directories, bitmap layout, and other physical indexing remain
private and reversible behind density evidence. `dreamvm-gc` composes this core
inside `ProcessHeap` and owns its exclusive mutation and collection policy.
`RegionAttachment`, attachment occupancy, publication guards,
attachment-specific ownership, and attached receipts remain unselected 5c
concerns.

Under the migration feature, the owner replaces the safe young and old vectors
and old `HeapRegions`. It is never an additive sidecar, `ProcessRareState`
field, scheduler table, or PID table. Fixed direct process-space authority is
hot; descriptor storage is lazy and cold. Coallocated B5 is the sole selected
organization; B4 and its selector are deleted. A later inline owner after C3
remains a private placement question. Owner generation, scope epoch, and
per-slot `DescriptorSlotGeneration` are distinct nonzero, nonwrapping
identities. A stopped replacement keeps the globally unique owner generation
and advances only its owner-local scope epoch. Independent owners therefore do
not serialize publication through a VM-global revision clock.

Direct process projection touches only fixed owner-local process-space state.
It performs zero attachment-page or VM-domain work and no lookup, lock,
reference count, allocation, atomic operation, counter update, or observation.
In 5b exclusive owner or collection authority installs a complete descriptor
payload while unreachable, assigns or advances its
`DescriptorSlotGeneration`, and only then makes qualified references
constructible. Slice 5c may select a cold publication guard and its
nonpanicking rollback and accounting law only with the attachment schema.

The VM runtime-owner group claims one `TermDomainState` exactly once and the
scheduler-owned `Environment` holds that domain only to coordinate
nonwrapping owner and scope generations and terminal state. It never owns,
discovers, or projects process RegionSets. Teardown seals new owner, scope, and
descriptor-slot admission without blocking. Each scheduler drops its
`ProcessHeap` values, `RegionSetOwner` values, and local term stores before it
can release that lease. A later selected 5c publication guard must borrow and
drain under the same lease. The final lease terminalizes the term domain
exactly once; the identity owner terminalizes only afterward.

The selected B5 lower boundary certifies the RegionSet storage owner as
`Send + !Sync`. Its sole canonical-foundation `unsafe impl Send` moves the
unique optional allocation handle without moving the allocation. Exhaustive
compiler assertions require every admitted in-allocation record and direct
storage word to be `Send`. The raw handle, partial draft, `TermScope`,
`TermRef`, resident builders, a future 5c publication guard, and the exact
RegionSet execution or collection authority remain `!Send + !Sync`; running
access cannot cross the move. C3 may transfer a resident only after a consuming
quiescence transition publishes every root and continuation, ends all such
access, and removes or pins thread-affine attachments. The resulting
safe-by-type `Send` resident core and destination installation belong to C3;
this crate does not claim that integration or use an aggregate resident unsafe
auto-trait implementation.

C1 crosses five ordered review slices: contracts and layout proof; canonical
Fragment backing plus root identity; VM term-domain and publication
ownership; focused internal append-only attachment, projection, and read scan;
then production scan and reuse convergence. The final slice is reviewed as 5a
typed
full-scan adapter; 5b atomic complete-holder, B5 heap-owner, and heap-only
resident-mailbox replacement, including the complete major or explicit full
trace for descriptor retirement and reuse. If 5c selects attachment, it extends
that trace with typed quiescence, receiver-exit cleanup, attachment retirement
and reuse, current-main layout, and density evidence before opening public and
inbox zero-copy attachment. Complete holder correctness is the 5b exit
condition, not a claim about this lower checkpoint.
Empty, single-root, and tiny backing measurements must pass before any such
mailbox integration.

Under `term-heap-kernel-migration`, one private `TermDomainOwner` starts with
the first non-cloneable `SchedulerTermLease` through a one-shot claim in the VM
identity runtime-owner group. Primary assembly moves that owner into the shared
environment and retains the first lease; each successfully constructed sibling
acquires one fresh lease. A second term domain cannot open for the same
`VmIdentityDomain`. VM-wide shutdown seals new lease, owner, scope, and
descriptor-slot admission, while worker-local drain does not. The final lease
terminalizes the domain exactly once.

The selected scheduler inventory is one exact mutable enumeration of
`ExecutionWord` slots. Its owner-bound root-scan identity carries only a weak
term-domain stamp, `RegionOwnerGeneration`, and lexical `TermScopeEpoch`; it
retains no VM identity, RegionSet backing, or projection authority. The HRTB
inventory cannot escape its callback or cross a thread. An exclusive
`RegionRootAdmission` performs shallow word and starting-locus validation
against the exact `ProcessHeap` owner before the lower coordinator consumes the
inventory.

The selected `ProcessHeap` now embeds the RegionSet owner, and its exact
coordinators listed above are real consumers. Completing every upper
holder, scheduler publisher, native statepoint, literal producer, and terminal
root category remains the atomic integration boundary. The default `Term`
runtime and legacy collector remain until that complete cut is green. The 5c
attachment and projection surfaces remain unselected private evidence.

The [term and heap migration design](../design/term/term-heap-kernel-migration.md)
defines the schemas and atomic interpreter-only V1a boundary. The
[holder and detachment inventory](../design/term/execution-word-holder-inventory.md)
owns every current storage site and bridge deletion prerequisite. No
additional upper constructor lands until those authorities and the
`dreamvm-gc` scope agree.

## Identity contract

Atoms, pids, ports, references, and node names have one canonical identity in
`erly-symbols` (ADR 0004). `dreamvm-term` may attach an index, generation, or
other compact VM representation, but it does not define a competing identity.
Equality, ordering, hashing, display, and wire conversion ultimately preserve
the canonical value.

`AtomIndex` carries both the canonical atom and its process-wide registry
index. Its packed fields are an implementation aid, not an equality key. An
index that does not fit the packed representation is an invariant violation
and is rejected at construction instead of being truncated.

`Pid`, `Port`, and `Ref` are private Internal/External wrappers around the one
canonical `erly-symbols` value. Internal values retain their
`VmIdentityDomain` plus compact numeric fields; External values retain the
complete canonical value and its exact node-incarnation lease. Runtime
routing validates the wrapper's domain and derives a typed local key before
any canonical projection. Wire, display, and observability boundaries project
back to `erly_symbols`. `NodeName` is re-exported directly.

A local `FunClosure` keeps an init-pid identity only as a VM provenance anchor.
It also retains signed legacy `old_index` metadata, which is the FunT table
position for loaded code, separately from the compiler-assigned index used to
resolve loaded lambdas. ETF-decoded local funs retain the sender's accepted
signed value, which need not identify a local table position.
Display, `fun_info(index)`, and ETF use `old_index`; equality, ordering,
hashing, portable hashing, and dispatch continue to use the established
identity fields and ignore it.
OTP does not expose or serialize the process that formed the closure:
`NEW_FUN_EXT` always carries that VM's reserved pid `(0, 0)`, and decode
validates then discards the supplied creator numbers. DREAM preserves the
Internal or External identity space needed by later wire projection while
normalizing those numbers to the init pair.
Destination-aware cross-VM transfer likewise replaces a local fun's anchor
with the receiving VM's init pid, matching the effect of an OTP
`NEW_FUN_EXT` decode. Identities captured in the fun environment still follow
the ordinary Internal-to-External transfer rule.

Atoms are immediate words backed by the process-wide immutable atom registry.
Pids, ports, and references are boxed. Their private wrappers fit the guarded
48-byte boxed payload without a second allocation; retained Internal values
resolve node and creation from their domain, while External values keep those
fields explicitly.

`VmIdentityDomain` is the ADR 0040 construction nucleus. Independent domains
remain distinct even when both currently report `nonode@nohost`/creation `0`;
clones compare by shared allocation identity. Its `VmWireIdentity` projection
publishes node and creation together as one atomic snapshot; reads are
lock-free, so a reader cannot combine two distribution incarnations. Process
tables, port tables, schedulers, reply capabilities, and host handles share
this handle at construction.

Each domain also owns one opaque process-lifetime `LOCAL_EXT` hash seed. Clones
share it; independent in-process VMs receive distinct seeds. The seed remains
stable across distribution node-name and creation transitions and is not a
portable identity or public security token.

The private domain state is typed as non-distributed, distributed, or
terminal, with a private pre-activation reservation. A coordinator reserves a
non-forgeable, non-cloneable incarnation token before transport acquisition.
Activation commits one complete registered node and creation; an exact repeat
is harmless only with that same token, and only consuming that token can reset
the exact active generation. Dropping a reservation before publication rolls
it back. Dropping active authority fails closed and leaves the published
incarnation in place. Closing or detaching only a listener does not reset it.
The unnamed CLI's on-demand owner returns it to
`nonode@nohost`/creation `0` on `net_kernel:stop/0`, and a later start reserves
and publishes the next complete incarnation.

Distribution activation participates in one process-wide exact
`(node name, creation)` registry. Static activation raises requested creations
below `4` to `4` and advances past retained pairs, matching OTP's `setnode`
rule. Dynamic NameMe activation cannot change the peer's proposal, so it
reserves that exact pair or rejects the handshake. An uncommitted reservation
rolls back on drop. An active domain retains the committed pair, and a
distributed Terminal domain keeps it retained while any domain handle can
still project that final identity.
Creation probing reuses the canonical node atom across every occupied pair and
the selected wire snapshot; it does not allocate node-name storage while
holding the process-wide registry lock.

Schedulers jointly retain a small runtime-owner token.
All acquisitions for one domain join the same runtime-owner group, so an
independently requested handle cannot terminalize the VM ahead of another.
Dropping an ordinary domain handle has no lifecycle effect; dropping the final
runtime owner terminalizes the domain and leaves its last complete snapshot
readable through retained handles. A standalone node owns the same kind of
token when it is not attached to a scheduler-backed VM. The canonical
non-distributed projection is cached, so the lock-free read path does not parse
or allocate `nonode@nohost` per observation. VM-bound ETF and generic
conversions classify only an exact current node/creation as Internal; stale
and foreign values remain External. Cloning, detaching, copying, and mailbox
staging preserve provenance, and known-source cross-VM transfer externalizes
without reclassifying the result as destination-local.

OTP textual local references have a narrower shape than portable ETF
references. `classify_local_text_ref` accepts exactly three or five numeric
words, checks the 18-bit first word and the fixed ordinary-scheduler total,
and applies OTP's five-word pid-before-magic precedence. The separate
materializer preserves marker-bearing ordinary fallback after a missing magic
payload without weakening the general reference constructors. Its input is an
opaque value that only the classifier can construct, so callers cannot bypass
those checks by assembling a materializer variant directly. The BIF layer owns
text parsing and future resource lookup; this crate owns only the validated
Internal identity.

Both ordinary and magic references project through the reference variant.
Payloads may carry a hidden save hook for operations that actually expose a
recoverable reference identity. A VM identity domain retains a deduplicated
weak set of recovery services and consults them only for exact three-word
local magic identities; ordinary, pid, foreign, and expired references remain
ordinary terms. The term layer defines this dependency-inversion seam but
knows nothing about any higher-layer allocation or recovery registry.

Destination-aware transfer preserves a same-VM magic reference and its exact
payload. When an Internal magic reference crosses to another VM, DREAM matches
OTP distribution: it publishes the optional weak source-recovery association
only after the complete destination candidate validates, strips the payload,
and transfers an ordinary External reference. A payload-bearing External shell
is likewise stripped without invoking a save hook, while retaining its exact
External provenance. Direct inbound transfer does not internalize or recover
that provenance. Returning the ordinary reference through ETF may recover the
payload at its exact source while the original allocation remains live.

Save hooks run in deterministic term traversal order after all other transfer
validation. If a later hook rejects, no destination term is returned, but
earlier successful publications may remain. Those entries are idempotent,
weak, and non-owning for the current native-resource recovery service, and they
expire with the source allocation. The exact
magic preparation census has a typed storage error before any payload clone.
This does not broaden the existing allocator contract: general transfer work,
value, map, and fun scratch remains the process allocator-abort boundary.
Legacy `ResourceRef` values keep a separate representation because they have
DREAM-native explicit-close and tombstone semantics, but their BEAM-visible
type still mirrors OTP NIF resources: `Term::is_reference()` remains true
before and after close. `is_resource()` identifies the representation and
lifecycle; it does not define a competing BEAM term category.
That pointer-identity extension has no portable OTP hash: `phash2` and `phash`
reject it with `badarg`, including when nested. Rustler resources use ordinary
magic-reference terms instead and therefore hash through their reference
identity like they do on ERTS.

`BifRef` is similarly process-local but is not a portable identity. A registry
assigns its numeric dispatch slot at VM construction. `BifSymbolizer` maps a
live handle back to its canonical module/function/arity for internal
relocatable producers, and `BifResolver` binds that MFA in a destination VM.
Persistent data must carry the MFA, never the numeric handle.

## Ownership and copying

The normal arena-enabled runtime has two storage domains:

- process-owned terms may contain cons cells in that process's collectable
  region and process-local boxed payloads; and
- detached terms use heap-independent storage suitable for ETS,
  `persistent_term`, timers, module literals, and cross-thread staging.

`Term::clone()` is an ownership operation within the current domain. It is not
a substitute for copying a term across process heaps. `Term::copy_into()`
performs the destination-aware copy corresponding to OTP's `copy_struct`: it
rebuilds process-owned structure in the destination while retaining immutable
off-heap sharing where that is safe. Structural cloning and destination copying
walk cons cells, tuples, flat maps, fun environments, and native-record values
iteratively, so accepted term depth does not depend on the native thread stack.
Flat-map copying drains completed children directly into the destination pair
vector; it does not allocate an intermediate child vector.

Final-owner destruction is stack-safe across the complete term graph, not only
along a proper list tail. Nested cons heads, tuples, flat and HAMT maps, fun
environments, and native-record fields are drained through an iterative
thread-local worklist. Under `unsafe-arena`, dropping a non-final `Rc` or `Arc`
owner still only releases that reference; interior destruction begins exactly
once, when the final owner goes away.

Public `Term` display and debug formatting are also iterative across every
compound position they expose. Flat tuples, maps, records, and list spines
advance with constant traversal state with respect to width. Displaying a HAMT
keeps the existing borrowed pair vector needed for deterministic sorted-key
output. Formatting remains linear in the emitted output and propagates writer
failure immediately once the writer reports it.

In the current production representation, use `OffHeapTerm::detach()` when a
value must outlive its source process or be stored outside a process GC root.
Its private field ensures construction goes through the detach operation.
`Arena::off_heap()` and `with_shared_boxes()` are lower-level implementation
tools for the same boundary; the atomic-allocation scope is crate-private so
callers cannot wrap an atomic outer box around process-local children and
mistake the result for a detached graph. The selected migration removes these
seams from every reachable boundary and deletes all remaining runtime uses in
Slice 5b. C2 cannot recreate them.

`Arena::for_region(&mut Region)` is an unsafe scheduler/collector capability.
The caller keeps every escaped term in the owning process's GC root set until
collection rewrites it, and never reads a term after its region is reclaimed.
Application code does not use this constructor.

`enter_current_arena` is the lower-level dynamic-scope counterpart used by the
GC and scheduler integration. It is unsafe because a raw `Term` cannot carry
the installed region's lifetime. Its required guard restores the previous
thread-local arena and allocation-pressure state on drop or unwind, but the
caller must still keep the region alive and exclusively owned until then. A
weak heap-liveness token makes teardown fail closed if an unsafe caller leaks a
guard or a nested context's previous heap dies; it does not make leaking the
guard sound. The scheduler's feature-gated callsite discharges that contract;
safe application code cannot install a process arena.

The low-level `Term(u64)` type is deliberately `!Send + !Sync`. A raw term may
point into a process-owned region or use non-atomic ownership, so Rust must not
allow it to cross or be shared across scheduler threads. Runtime code detaches
or destination-copies a value before a thread handoff. `OffHeapTerm` certifies
that VM-internal boundary; the application-facing `OwnedTerm` provides the same
detached ownership guarantee without exposing raw terms.

## External manifest authority

The doc-hidden `external_manifest` module is the safe owner-agnostic lifetime
nucleus for payloads named by the selected non-owning external execution word.
It lives in `dreamvm-term` because binaries, resources, magic payloads,
identity or external-node leases, literal generations, typed deferred-family
leases, and process attachments all need a common lower layer. No manifest
carrier stores `Term` or `OffHeapTerm`. The manifest nucleus does not change
`Term`, construct an external word, resolve an ordinary process word, or own a
process heap, collector, mailbox, or literal registry. Its production join
pairs storage and manifest authority inside the RegionSet core without owning
their higher-level policies.

`ExternalManifestVmOwner` establishes one VM-bound protocol domain. A
move-only `ManifestBuilder<L>` acquires concrete typed carriers and seals them
into a move-only `ExternalManifest<L>`. Invalid acquisition returns the
unconsumed carrier. Dropping a partial builder, unwinding through construction,
retiring a manifest, and closing an attachment table release carriers through
their ordinary Rust `Drop` implementations. Dropping the VM protocol owner
terminalizes new admission only. Existing manifest and table owners retain
their carriers until those owners subsequently retire, close, or drop. The
protocol has no forced finalization hook, boxed callback, dynamic-dispatch
release path, or inferred `L: Clone` operation. Cross-VM use is rejected unless
a concrete adapter explicitly reacquires every destination carrier.

That generic form remains the safe protocol nucleus. The current private
Fragment cohort hides an exact carrier manifest behind
`LocalFragmentManifest`. Its exact typed carrier families are Binary,
Resource, MagicRef, and ordinary External `Pid`, `Port`, and `Ref` identity.
The selected Fragment and owned-value coordinators carry those owners into B5
without exposing the manifest or calling a carrier trait object, vtable, boxed
callback, or type-erased release operation. Resource and MagicRef Fragment
producers remain outside the current private lower cut. Portable module
activation uses its separate Binary and ordinary External identity manifest;
its literal-specific map importer and CodeServer publication remain open.

Fragment-manifest carrier destructors must not unwind. Binary carrier release
is contained per frozen owner. Resource carrier release is contained per exact
one-owner box without invoking `ResourceRef::close`. MagicRef carrier release
uses the central `MagicPayload` terminal firewall and invokes neither save nor
recovery, while empty manifests have no carrier to drop.
Surrounding Fragment construction and transfer may unwind safely because every
partial batch remains a typed owner. A Magic destructor is already contained
per `MagicPayload`. B5's separate generic descriptor and header retirement
contains non-Magic and injected incidents, continues through later records,
and deallocates once.

The manifest protocol is below the higher Fragment lifecycle state machine.
Its `Standalone` and `Attached` locations describe only where carrier
authority lives. They do not represent or enforce `Unique`, `Shared`, or
`AttachedShared`. The Fragment owner keeps the attachment table private and
exposes partition operations only while it holds its own
irreversible unique-state capability. Shared fragments cannot adopt a segment
or integrate merely because this lower-layer type exists.

The proof-only structural seal is also below this join and owns no manifest
entries. Its consuming rejection drops structural segment and root storage;
it does not record a lease release or claim a `Retired` Fragment terminal. A
later real `Building` owner combines the structural proof with this manifest
nucleus and separately proves exactly-once release of every acquired entry on
seal failure.

One manifest entry is one descriptor edge. If descriptors in two segments
retain one shared binary or resource allocation, a concrete adapter acquires
two carriers with the same owner generation and different segment metadata.
Partitioning one segment drops only that segment's carrier. The shared
allocation remains alive through the other carrier. Exact-generation literals
need adapters from `dreamvm-ir` and `dreamvm-code-server` into the layer-4
literal-generation carrier. This crate owns storage and manifest pairing in
the canonical B5 `RegionSetOwner` core. `dreamvm-gc` owns collection policy
and `dreamvm-process` owns mailbox and Fragment share-state policy; neither
owns a second attachment representation.

`ExternalAttachmentTable<L>` is a safe proof nucleus with one global epoch.
That proof layout is historical 5c candidate evidence, not the selected 5b
clock model. Production 5b uses distinct nonwrapping owner generation, scope
epoch, and `DescriptorSlotGeneration`. A higher `RegionSetOwner` core pairs
each descriptor slot with one complete qualified payload and proves that its
root and interior-edge scan is complete. It uses no
`RegionAttachment::{Fragment, Literal, Deferred}` shape, attachment receipt,
or publication guard in 5b. Slice 5c may extend the neutral slot law only after
fresh selection and its full trace, quiescence, cleanup, retirement, reuse, and
density proof.

ADR 0041 freezes `external-manifest-v1` around this consuming law. The
production join additionally records one entry per descriptor edge, including
its segment and word offset, exact owner generation, and typed lease kind. It
binds that manifest to `fragment-v1` and `region-set-v1`; the present nucleus
alone is not a Fragment or production attachment authority.

The production conservation snapshot states, per payload family,
`acquired = released + outstanding`. Cumulative ownership transitions are
separate telemetry because one entry can cross seal, attach, and partition
boundaries. The domain pays a fixed twenty-four `AtomicU64` fields plus a
saturation flag, 200 bytes on the supported 64-bit target. Acquisition and
release issue
relaxed atomic updates only on cold manifest lifecycle boundaries. Zero-count
families and empty transitions issue no update. Saturation makes the aggregate
snapshot explicitly inconclusive rather than wrapping. Direct process-word
projection performs no lookup, refcount, dispatch, or counter update. Bounded
tests keep a separate handle for each payload kind and owner generation,
proving exact destructor cardinality without adding an unbounded production
map.

The design and failure evidence are recorded in the
[external manifest lease authority packet](../perf/experiments/external-manifest-lease-authority.md).

## Cargo features

`dreamvm-term` has no default Cargo features, but the base representation still
contains its audited tagged-pointer kernel.

- With neither feature enabled, cons cells use the thread-local slab pool and
  retain per-term RAII ownership. The `safe-cons-box` feature replaces that
  pool with one safe `Box` allocation per cons cell.
- `unsafe-arena` enables process-owned cons regions, destination-aware deep
  copying, and the raw collector primitives in `arena_kernel`. The top-level
  `dreamvm` crate enables this feature by default.
- `test-observability` exposes caller-thread counters for physical storage,
  ownership, graph-copy, and detach work. Normal builds contain neither the
  counter storage nor the recording statements.
- `term-heap-kernel-migration` selects the maintainer-only C1 migration
  vertical. It provides the eight-byte `ExecutionWord`, B5 `RegionSetOwner`,
  `RegionSetTermRef`, Fragment lifecycle, `OwnedTerm`, `OwnedTermCohort`,
  `DetachedTerm`, and `PreparedTermBuildPlan` used by the selected
  `ProcessHeap` and complete-root coordinators. Raw word constructors,
  decoders, Fragment storage, manifest entries, and RegionSet ownership remain
  private. Projection and mutation require the exact nonescaping owner scope.
  Cargo rejects combining this feature with `unsafe-arena` or the internal
  `legacy-owning-term-abi` requirement. The feature does not assert that every
  runtime holder, module literal, public producer, or default collector has
  migrated.
- If feature unification enables both `safe-cons-box` and `unsafe-arena`, the
  safe cons-box ownership path takes precedence. This combination is useful for
  compatibility checking, not as the normal runtime configuration.

The former RA-1 address, collector/root, and RA-2 Fragment tournament feature
and its shadow kernels are retired. Their
[address](../perf/experiments/term-address-tournament.md),
[collector/root](../perf/experiments/term-collector-root-tournament.md), and
[Fragment](../perf/experiments/term-fragment-tournament.md) reports remain as
historical selection evidence. Git history retains the exact packet source;
the current crate exposes no tournament feature, module, example, or benchmark.

The slab pool and arena kernel are separate unsafe mechanisms. The slab pool
amortizes cons allocation while retaining RAII; the arena feature changes cons
ownership to the process GC. ADR 0009 governs their measurement and equivalent
behavior requirements. ADR 0013 governs the always-present tagged-word kernel.

### Focused storage observation

`TermStorageObservationSnapshot` counts boxed outer allocations by payload
family and separates sole-owner `Box`, process-local `Rc`, and detached `Arc`
storage. Cons allocations separately identify owned boxes, the thread-local
pool, process regions, and shared atomic cells. Region counts are recorded at
the bump primitive, so they include constructor allocation and collector
evacuation. Clone and drop counters name the physical action, including
immediate and region no-ops, `Rc` and `Arc` retains or releases, owned cons-box
release, local pool recycling, remote pool recycling, and independently owned
structural copies. Consuming an owned projection records the same outer-owner
release as `Drop` because both perform the same physical release.

Pool release distinguishes direct local recycling, enqueue to a live remote
owner, atomic orphan release after the owner exits, final orphan release with
slab reclamation, and the fail-safe unregistered leak invariant. The latter
must remain zero in every valid run.

Graph-copy counters keep the requested destination (`current`, an explicit
process region, or off-heap) separate from the effective representation mode.
The latter distinguishes independently owned storage, the process-arena policy,
the arena representation's out-of-slot mixed fallback, and shared off-heap
storage. A process-arena graph can mix region cons cells and local `Rc` boxes,
and a boxed-only graph can allocate no bump-region cons cells. Per-allocation
counters remain the exact physical authority. Visit counters then identify cons,
immediate, and per-family boxed cells traversed by the iterative copier. An
immediate `copy_into` has its own bypass counter because it never enters a
destination scope. Detach counters distinguish immediate roots from roots that
require a graph copy. Every heap detach therefore appears in both
`heap_detach_roots` and the off-heap graph-copy request and mode buckets;
those dimensions overlap and must not be summed. The counters deliberately
describe outer term storage; they do not claim allocator header bytes or infer
the private allocation cost of nested binary, map, resource, or closure
backing.

Detached-graph counters refine the off-heap request bucket at the physical
copy boundary. A heap-backed `copy_into(Arena::off_heap())` is one current
detached-graph build, whether reached through `OffHeapTerm::detach` or a direct
message-home copy. Its iterative traversal records copied tagged words.
Refcounted binary and bitstring leaves additionally record the exact
backing-retain action and occurrence-weighted retained slack between the
backing allocation and logical value bytes. Repeated occurrences of one
shared root each contribute because each copy performs a physical retain.
These figures are work and retention-pressure evidence, not unique
resident-byte accounting. Mutable match contexts do retain backing too, but
their original logical window is not recoverable from the current cursor
shape, so this narrower family omits them rather than inferring slack.

The present representation has no fragment header, explicit external
manifest, or attached, integrated, and retired ownership states. An
`OffHeapTerm` is a certificate around a detached per-cell graph, while inbox
storage can own the same graph as a raw `Term`. The observer therefore does not
publish invented transition or exactly-once manifest-release counters. The
[detached graph observation note](../perf/experiments/detached-graph-observation.md)
records this boundary and the RA-2 instrumentation prerequisite. The
[shadow RA-2 packet](../perf/experiments/term-fragment-tournament.md) now proves
candidate fragment counters and lifecycles in a separate safe kernel; those
counters remain absent from production until a real owner exists.

Taking a snapshot resets only the calling thread. Stopped snapshots merge with
saturating field-wise addition and retain no term value, address, scheduler,
or VM identity. This makes the observer suitable for load-tolerant physical
work packets while leaving normal execution structurally unchanged.

Cross-thread slab frees find their owner through an immutable, address-sorted
registry snapshot. Reads use `ArcSwap` and binary search without a shared lock;
the rare slab registration and final reclamation paths serialize publication
of a new snapshot. A reader holding an older snapshot also retains that slab's
storage, preserving the allocating-thread-dies-first lifetime guarantee.

Detached tuple updates preserve value semantics without re-detaching the
complete stored graph. A unique outer tuple is updated in place. Under the
arena representation, a shared outer root copies only its tuple slots into a
new atomic box; immutable nested detached terms retain their existing storage.
Allocation regressions pin zero allocations for a unique immediate-field
update and one new outer box for a shared-root update.

## Checked boundaries

The interpreter often validates operands before calling this crate, but the
public term primitives still preserve their own representation invariants:

- `Term::try_bitstring` reports views outside their backing bytes;
  `Term::bitstring` is the convenience form for already-validated bounds and
  documents its panic contract;
- `Term::bitstring_subrange` rejects a non-bitstring, integer overflow, or a
  range beyond the source value before constructing the result; and
- `BinaryMatchContext::set_bit_pos` rejects positions past the context end and
  leaves the cursor unchanged; and
- `OffHeapTerm::set_tuple_element` reports non-tuples and invalid one-based
  positions without changing the stored value.

Malformed external bytes are decoded by `dreamvm-etf` and the loader, which
return their own boundary errors before constructing a `Term`.

## BEAM semantics

Rust `Eq`, `Hash`, and `Ord` on `Term` use exact BEAM value semantics. The total
term order is:

```text
number < atom < ref < fun < port < pid < tuple < record < map < nil < list < binary
```

Resources occupy the reference rank as a DREAM extension. Exact equality keeps
integer and float values distinct and compares floats by their exact BEAM term
semantics. `Term::cmp_equiv_eq` implements coercing `==`-family equality, while
`Term::cmp_arith` implements the numeric comparison used by `<`, `=<`, `>=`,
and `>`. These named operations must not be replaced with Rust `==` or `Ord`
when a BIF requires coercing arithmetic semantics.

`Term::cmp_arith` clears the integer-vs-float tie-break at every nesting depth,
not just the top level: numerically-equal integers and floats nested inside a
tuple, list, or map value compare `Equal` under the arithmetic operators, and
floats use IEEE order (`+0.0 == -0.0`). Map *keys* are the exception: they are
always compared in exact order, so an integer key and a numerically-equal float
key stay distinct even under `<`. Both `Ord::cmp` (exact) and `cmp_arith`
(arithmetic) delegate to a shared comparator that threads OTP's ambient `exact`
flag through compound terms, mirroring `erts_cmp_compound`.

`biguint_to_f64`, `bigint_to_f64`, and `Term::as_number_f64` are the shared
BEAM numeric-coercion boundary. They reproduce OTP 29's `big_to_double`
machine-word limb walk for `fconv`, mixed arithmetic, math BIFs, match specs,
float bit-syntax fields, and native implementations of Erlang code such as
`rand`. That sequence can differ by one ULP from converting the complete
mathematical integer with a correctly-rounded library helper, so callers that
implement BEAM semantics must not substitute `num_bigint`'s `to_f64`. The
64-bit path is differentially pinned against raw IEEE-754 results from OTP; the
source-mirrored 32-bit path is not release-qualified until it has its own
32-bit OTP oracle.

Two maps are ordered by size, then by their key sets in ascending term order,
then by their values in ascending key order, comparing all keys before any
value. Atom
keys order by name, like atoms anywhere else; C BEAM's flat map physically
stores its atom run by atom-table index, but `compare_flatmap_atom_keys`
resolves that back to name order before returning a verdict, and an intern
index is not reproducible outside the VM that assigned it. One consequence is
that DREAM's `erts_internal:cmp_term/2` agrees with DREAM's and OTP's `<` on
every map pair, where OTP's own `cmp_term/2` takes an equality-only shortcut
that can disagree with OTP's `<`; see
[upstream footguns](../process/upstream-footguns.md).

Maps use a sorted flat representation through 32 entries and a HAMT above that
threshold. Constructors sort and deduplicate keys with later values winning,
matching `maps:from_list/1`. The HAMT is `HamtStore`, an `imbl` trie keyed by
`MapKeyBuildHasher`. That `BuildHasher` is fixed rather than `RandomState`, and
deliberately so: the trie's traversal order is what every undefined-order map
enumeration reports, so a per-process random seed would make the same program
enumerate differently on each run. It is the same fixed mixer the in-tree
persistent kernel routes on, so DREAM has one map-routing hash regardless of
which owner holds a map. The mixer is version-local and is not a wire contract;
it makes no claim to reproduce ERTS' private `erts_map_hash` bits. Large partial bitstrings preserve their bit
window and shared root; small extracted bitstrings use independent,
offset-zero storage. Whole-byte binaries use their canonical private byte
window.

`Term::hamt_enumeration_order` is the single authority for that traversal
order. Every surface BEAM leaves unspecified derives its sequence from it,
directly or through the snapshot below, which is how `maps:keys/1`,
`maps:values/1`, `maps:to_list/1`, the iterator, and map comprehensions stay
consistent with one another. The ordered surfaces (map comparison, `Hash`, and
ETF encoding) sort for themselves and never consult it.

Each HAMT storage object may lazily retain an immutable representation-order
snapshot for bounded map iteration. The snapshot clones only recursively
detached HAMT entries, so it is stable across collection and destination-aware
copying. A separate ascending key schedule amortizes comparison and hash
ordering only when every key has lifecycle-stable ordering. VM-local identity
keys bypass that schedule and scan the current visible order without
allocating. Unchanged `Term` clones share both caches; persistent mutation
always creates fresh storage with empty caches. The caches affect traversal
cost only, never map identity or the emitted comparison and hash streams. If
detached storage is shared across threads through `OffHeapTerm`, racing
builders publish through `OnceLock`, and every caller reuses the winning
immutable value.

The representation threshold is not part of ordinary immutable value identity:
a HAMT that shrinks below 33 entries can equal a freshly constructed flat map,
so both representations feed the same length-prefixed pair stream to `Hash`.
The OTP lifecycle edge is deliberately different. When an Internal identity
key changes visible order, a retained flat map keeps its physical slots;
equality, ordering, and hashing consume those stale slots, so rebuilding its
enumeration can produce a map that is neither `=:=` nor `==` to the retained
map.
This paragraph describes the current owning-`Term` representation only. The
selected `PersistentMapStore` uses the shared private 16-way HAMT kernel. Its
owning fixed-depth cursor reserves no heap storage and permits caller-owned
ordered materialization whose retained state contains only roots or positions.
Its scope-bound exact comparator reuses the same borrowed key-order authority,
clones no roots, and returns only an ordering plus detached accounting.
The private store orders same-VM identity shells by their lifecycle-stable
numeric fields, independent of distribution activation or terminalization.
Manifest-joined local MagicRefs use the same normalized reference shell, so
they equal an ordinary local reference with the same words while their opaque
payload remains outside equality, order, and hash. External MagicRef
provenance rejects during complete semantic validation before hashing,
comparison, or publication. The Store invokes no save or recovery, creates no
cache or materialized term, and adds no direct or additional per-Magic payload
owner edge beyond the existing retained Fragment manifest.
The legacy Fragment source and production MagicRef holder integration beyond
the selected counters vertical remain open.
For OTP 29 native records, the definition's exported flag participates in
exact equality, ordering, and hashing alongside module, name, and fields, as
it does in OTP's record comparison and external form. Regression tests pin
both laws because Rustler's VM-local term hash relies on the foundation
`Eq`/`Hash` contract even though its numeric result is not portable.
The semantic term builder can also construct that resident descriptor inside
one stopped replacement. Its purpose-bound native-record preparation joins a
complete-inventory resident-root prefix with activated module-literal roles,
so supplied fields and portable defaults become children of the same newly
published descriptor without exposing either cohort independently.
The separate OTP `phash2` algorithm hashes native-record definitions in
definition order but instance values in VM atom-table-index order. DREAM's
borrowed portable-hash adapter uses each `AtomIndex::index()` to reproduce that
runtime order. Consequently, as on ERTS, a multi-field record's numeric
`phash2` is exact within a VM but is not a cross-VM persistence format when
atom admission order differs. Empty and single-field records have no such
ordering ambiguity. Legacy `phash` for OTP 29 records remains an explicit
`badarg` boundary because DREAM's self-describing representation does not
retain the internal record-definition layout that algorithm consumes.

BEAM-observable behavior is tested against the OTP version pinned in
`mise.toml`. The representation is private so allocator, arena, and packing
changes may not alter equality, ordering, display, hashing, or ETF behavior.

## Dependencies and non-goals

The crate depends only on foundation libraries: `erly-symbols`,
`erly-term-hash`, `num-bigint`, `num-traits`, `imbl`, and `smallvec`. It
performs no I/O and owns no VM, scheduler, process table, exception state,
atom quota, ETF codec, or BIF registry.

Do not add scheduler or application policy here. Add a term representation or
projection only when the VM needs it, keep canonical identity in
`erly-symbols`, and put user-facing Rust encoding in `dreamvm-nif` or the SDK
facade.

## Runtime boundaries

- Low-level `Term` atom constructors do not know which VM owns a value. Reserve
  them for fixed protocol atoms and identities already admitted by a VM.
  Application code creates names selected at runtime with
  `dreamvm_native::process::Node::intern_atom`, which applies the owning VM's
  quota and reports both VM-local and process-wide capacity exhaustion.
- Current cross-thread APIs use `OffHeapTerm` (or the public NIF facade's
  `OwnedTerm`), whose constructors detach the value from process-owned regions
  before transfer. The selected lower migration provides move-only
  `DetachedTerm` and immutable Fragment-backed `OwnedTerm` for the converted
  process and coordinator paths. Public ownership and the remaining durable
  subsystems migrate only with their complete producer and consumer boundary.
  Raw execution words and their projection authority stay private. The default
  cutover remains open.

## Verification

Run the crate tests in each ownership configuration:

```bash
bash scripts/check-term-heap-kernel-matrix.sh
cargo test -p dreamvm-term
cargo test -p dreamvm-term --features safe-cons-box
cargo test -p dreamvm-term --features unsafe-arena
cargo test -p dreamvm-term --no-default-features \
  --features term-heap-kernel-migration \
  --lib execution_word
cargo test -p dreamvm-term --no-default-features \
  --features term-heap-kernel-migration \
  --test execution_word_ui
cargo test -p dreamvm-term --no-default-features \
  --features term-heap-kernel-migration \
  --test root_scan_identity_ui
cargo test -p dreamvm-term --no-default-features \
  --features term-heap-kernel-migration \
  --lib fragment_lifecycle
cargo test -p dreamvm-term --no-default-features \
  --features term-heap-kernel-migration \
  --test fragment_lifecycle_ui
cargo test -p dreamvm-term --no-default-features \
  --features term-heap-kernel-migration \
  --lib term_domain::tests
cargo test -p dreamvm-term --no-default-features \
  --features term-heap-kernel-migration \
  --test term_domain_ui
cargo test -p dreamvm-term --lib --release --no-default-features \
  --features term-heap-kernel-migration \
  execution_word::region_set::storage::tests
cargo test -p dreamvm-term --no-default-features \
  --features term-heap-kernel-migration \
  --test persistent_root_ui
for test_name in \
  execution_word::region_set::storage::tests::b5_miri_fault_matrix_drops_only_the_initialized_cold_prefix \
  execution_word::region_set::storage::tests::b5_miri_live_base_projection_and_drop_use_strict_provenance \
  execution_word::region_set::storage::tests::b5_miri_root_admission_binds_the_actual_marker_and_exact_loci \
  execution_word::region_set::storage::tests::b5_miri_stopped_growth_rewrites_aliases_and_shared_dag_from_new_provenance \
  execution_word::region_set::storage::tests::b5_miri_growth_fault_matrix_preserves_original_authority_and_roots \
  execution_word::region_set::storage::tests::b5_miri_expanded_typed_families_relocate_mixed_cycles_and_aliases \
  execution_word::region_set::storage::tests::b5_miri_expanded_record_faults_preserve_source_and_exact_drop_prefixes \
  execution_word::region_set::storage::tests::b5_miri_expanded_build_faults_drop_only_initialized_typed_records \
  execution_word::region_set::storage::tests::b5_miri_hamt_alias_fault_commit_and_fragment_teardown_are_exact \
  execution_word::region_set::storage::tests::b5_miri_binary_lease_scan_distinguishes_aliases_from_shared_payload \
  execution_word::region_set::storage::tests::b5_miri_binary_match_context_only_root_retains_exact_lease \
  execution_word::region_set::storage::tests::b5_miri_binary_relocation_and_fault_rollback_preserve_lease_authority \
  execution_word::region_set::storage::tests::b5_miri_native_resource_binary_rollback_commit_and_drop_are_exact \
  execution_word::region_set::storage::tests::b5_miri_resource_grow_collect_and_receiver_loss_preserve_exact_arc \
  execution_word::region_set::storage::tests::b5_miri_magic_ref_grow_and_collect_preserve_exact_shell_without_save \
  execution_word::region_set::storage::tests::b5_miri_stopped_collection_compacts_cycles_and_retires_unreachable_owners \
  execution_word::region_set::storage::tests::b5_miri_fragment_copy_alias_numeric_identity_record_rollback_and_retirement \
  execution_word::region_set::storage::tests::b5_miri_fragment_binary_copy_alias_fault_relocation_and_retirement \
  execution_word::region_set::storage::tests::b5_miri_fragment_resource_copy_alias_fault_relocation_and_retirement \
  execution_word::region_set::storage::tests::b5_miri_fragment_magic_copy_alias_fault_relocation_and_retirement \
  execution_word::structural_fragment::tests::boxed_numeric_scanners_reject_every_noncanonical_layout \
  execution_word::fragment_lifecycle::tests::boxed_numerics_use_the_existing_shared_owner_and_final_terminal \
  execution_word::fragment_lifecycle::tests::fragment_shared_miri_partial_publication_and_final_drop_are_exact \
  execution_word::fragment_lifecycle::tests::fragment_shared_miri_accounting_exhaustion_rolls_back_root_batch \
  execution_word::persistent_map::tests::persistent_root_miri_fault_matrix_retires_complete_cohort_once \
  execution_word::persistent_map::tests::persistent_root_miri_clone_drop_preserves_one_cohort_terminal \
  execution_word::persistent_map_store::tests::persistent_map_miri_path_copy_fault_and_terminal_matrix \
  execution_word::persistent_map_store::tests::persistent_map_numeric_fragment_miri_faults_and_final_retirement_are_exact \
  execution_word::persistent_map_store::tests::persistent_map_local_identity_miri_fault_and_retirement_matrix \
  execution_word::persistent_map_store::tests::persistent_map_local_magic_miri_fault_and_retirement_matrix \
  execution_word::persistent_map_store::tests::persistent_map_resource_miri_fault_and_version_retirement_matrix \
  execution_word::persistent_map_store::tests::persistent_map_binary_miri_fault_and_retirement_matrix \
  execution_word::persistent_map_store::tests::persistent_map_nested_store_miri_fault_census_and_retirement_matrix \
  execution_word::persistent_map_store::tests::persistent_map_fragment_map_miri_fault_replace_remove_and_retirement_matrix \
  execution_word::persistent_map_store::tests::persistent_map_ordered_materialization_miri_lifecycle_and_fault_matrix \
  execution_word::persistent_map_store::tests::persistent_map_exact_compare_miri_fault_and_retirement_matrix
do
  MIRIFLAGS=-Zmiri-strict-provenance \
    cargo +nightly-2026-01-19 miri test -p dreamvm-term --lib \
      --no-default-features \
      --features term-heap-kernel-migration \
      "${test_name}" -- --exact
done
# CI repeats the pinned command for the selected B5, Fragment,
# PersistentRoot, and PersistentMapStore production-precursor groups.
cargo test -p dreamvm-term --doc
```

The canonical matrix also runs the scheduler's focused owner-bound inventory,
exact-locus rejection, and dynamic-native rejection tests under the same
migration-only feature graph. It asserts that both reusable test facades retain
their ordinary arena defaults while their scheduler dev-dependency edges keep
those defaults disabled for this composition.

The selected RegionSet evidence Miri lane is pinned to
`nightly-2026-01-19`; changing that pin is an explicit CI and documentation
update. Its MagicRef grow-and-collect row exercises central `MagicPayload`
clone and final retirement through the selected physical owner. Every
lifecycle group retains Miri leak checking.

The ordering differential lives in `tests/term_ordering_differential.rs`; the
representation oracle lives in `tests/golden_vectors.rs`; property tests cover
ordering, maps, and bit matching. Criterion benches under `benches/` measure
allocation, copying, maps, bit fields, closure construction, and cons-slab
owner lookup. The `cons_registry` lasting A/B compares the immutable snapshot
with the former read-locked linear scan. On the loaded development host, the
sixteen-reader snapshot arm measured `318.73 us` versus `7.2396 ms` for the
legacy arm. Treat those wall values as directional and host-load-qualified;
rerun the benchmark when evaluating a target machine.

The `match_context_projection` A/B walks a 1 MiB binary as aligned 32-bit
fields through the shipped `unsafe-arena` representation. The checked unique
projection measured 1.7264 ms versus 9.0749 ms for the former generic
copy-on-write projection, a 5.26 times throughput gain. The maintained full
`subsys_binparse` row simultaneously fell by 44.1% of DREAM instructions and
preserved exact OTP output. The dated environment, profiles, tier evidence,
and retain decision live in
[`bitmatch-ownership-repair-2026-08-02.md`](../perf/runs/bitmatch-ownership-repair-2026-08-02.md).

All DREAM reference sources currently share one process-wide 64-bit atomic
sequence. Allocation is lock-free on the ordinary path and fails loudly after
issuing the final value instead of wrapping and reusing a reference identity.
The sequence maps to OTP 29's three reference words rather than splitting at a
32-bit boundary: word zero holds the low 18 counter bits, word one holds
counter bits 18 through 31 plus OTP's thread/marker fields, and word two holds
the high 32 bits. Scheduler-owned timers use word one's low 16-bit thread
field; magic and Rustler resource references use OTP's word-one magic marker.
All forms preserve the full counter and the ordinary three-word encoded length.
Pinned OTP 29.0.5's 64-bit source cycles only at mathematical exhaustion;
DREAM deliberately refuses that final reuse because retained terms and weak
magic-resource recovery require an identity never to alias a prior allocation.
ADR 0040's Internal wrapper now stamps every locally materialized reference
with its exact VM domain; the numeric source remains shared and non-wrapping
so co-resident VMs cannot accidentally mint the same canonical identity.

Miri checks the unsafe allocation kernels:

```bash
cargo +nightly miri test -p dreamvm-term cons_pool
cargo +nightly miri test -p dreamvm-term --features unsafe-arena arena_kernel
```

Follow the [working loop](../process/loop.md) for checkpoint and integration
validation.

See also [ADR 0004](../decisions/0004-identity-types-live-once.md),
[ADR 0009](../decisions/0009-feature-gated-unsafe-performance.md), and
[ADR 0013](../decisions/0013-narrow-term-representation.md), as amended by
[ADR 0041](../decisions/0041-separate-execution-words-from-term-ownership.md).
