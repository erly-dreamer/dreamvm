# 0049: Coallocate the production RegionSet

Status: Accepted (original physical selection retired; holder and semantic contracts retained)
Date: 2026-08-09

Supersedes: ADR 0046 (RegionSet storage evidence kernel).

Amends: ADR 0009 (unsafe performance paths), ADR 0013 (canonical tagged-word
kernel), ADR 0024 (default-on legacy JIT), and ADR 0041 (execution words and
separate storage ownership).

Clarifies: ADR 0060 (the original B5 module hosts the storage segment and
its append writer; the current implementation uses safe storage).

Relates to: ADR 0008 (differential testing), ADR 0028 (allocator posture), ADR
0048 (direct runtime authority cutovers). The original layout trials remain
in source history; they do not describe the current safe storage.

Current physical amendment: [ADR 0058](0058-deliver-interop-and-performance-together.md)
reopens the original single-allocation requirement. The current implementation
retires the raw coallocated kernel in favor of one stable allocator-aware
boxed core, independent initialized young and old word/start buffers, and a
safe cold-slot vector of typed records. Term forbids unsafe code. One
`RegionSetOwner` remains authoritative; no selector or raw fallback survives.

This physical conversion preserves the holder cut and semantic contracts
below, including qualified literal origins and replacement Minor, Full and
Hibernate. It does not establish preserving Minor, S5 completion, resource
acceptance or performance recovery. Fresh property, fault, allocator, density,
Miri and pinned-OTP evidence remains required; historical coallocation evidence
does not qualify the safe owner. [ADR 0063](0063-bounded-data-operations.md)
remains Proposed for its wider bounded-operation and collection design.

The original decision and rationale below describe the retired coallocated
selection. Its narrow unsafe exception is historical and grants no permission
to reintroduce that kernel or add unsafe algorithms.

## Context

ADR 0041 selects one `RegionSetOwner` inside each process heap as the sole
storage authority behind copyable execution words. The safe layout work closes
the semantic owner, root, clock, descriptor, and stopped-relocation contracts.
Its attachment work is historical evidence for the separate 5c decision. It
also shows that every safe physical composition considered for the production
owner misses at least one mandatory size, allocation-count, stable-address,
arbitrary-object, or lookup-depth constraint.

ADR 0046 authorized a production-unreachable raw tournament between B4 and B5.
B4 keeps a separate owner core beside one backing allocation. It is useful as
a falsification control, but preserves a second allocation or indirection at
the foundation of every process. B5 coallocates the marker, owner header, and
all backing sections. It is the only candidate that directly satisfies the
selected one-owner placement and density contract without compensating
elsewhere in every process.

DREAM does not need a durable B4 backend to prove that conclusion in
production. Keeping B4, B5, and a selector through Slice 5b would create the
representation fork that ADR 0041 was written to remove. The remaining work is
to make B5's raw lifetime kernel auditable and correct, then switch every
holder to it atomically.

## Original decision

### B5 is the sole C1 physical representation

DREAM selects the coallocated B5 organization as the only production
`RegionSetOwner` representation for C1. One allocation contains the canonical
owner header and every direct and cold backing section described by the
checked layout. One thin private handle in `ProcessHeap` identifies that
allocation. No separate owner-core allocation, runtime candidate tag,
representation selector, safe physical peer, or operator feature survives.

The production module is
`crates/dreamvm-term/src/execution_word/region_set/storage.rs`. It is the one
private audited unsafe module for this representation. The tournament's
`storage_kernel_raw.rs` is not renamed into production because its B4 session,
candidate, observation, and quarantine contracts are rejected scaffolding.

The first production layout is an explicit 64-bit pointer contract. A
non-64-bit target fails compilation before it can construct an execution word
or owner. `ProcessHeap` holds one eight-byte, eight-aligned niche-encoded
handle. The allocation begins with one 56-byte, eight-aligned B5 header: the
exact 24-byte `PublicationTargetMarker` followed by one private eight-byte
layout-format word and a private safe vector of qualified literal origins.
An inhabited owner then lays out, in order through checked
`Layout::extend` and final padding, the canonical descriptor, young words,
young exact-start metadata, old words, old exact-start metadata, and cold
slots. An empty owner allocates only the 56-byte header and no direct or cold
backing. Section offsets are results of the checked layout, never hard-coded
pointer arithmetic. There is no candidate discriminant.

#### Qualified literal identity metadata

Repeated calls returning the same module literal must preserve physical
aliasing, including after collection. The real `map_ops_test` fixture observes
this through pinned OTP's `erts_debug:same/2`; copying each fetch independently
does not satisfy that contract. Exact activation qualification and original
Fragment object coordinates identify an origin, without retaining callable
code or comparing values for equality.

The origin vector belongs to the existing allocation header. This adds fixed
header overhead while preserving the eight-byte process owner handle and the
single audited allocation, initialization, projection, and retirement paths.
Its empty state allocates no separate storage. Metadata capacity contributes
to physical memory accounting and is reserved fallibly before publication;
it does not change logical BEAM binary heap charges.

Origin coordinates are weak metadata, not collection roots. Collection keeps
only entries whose objects are traced and rewrites them through the existing
forwarding map. Moving builds and imports prepare rewrites before the same
atomic owner replacement. Nonmoving appends prepare new entries before the
existing tail writer publishes initialized lengths. Detached values carry
qualified origins through their existing immutable Fragment owner, with
receiving VM qualification before reuse.

This correctness amendment introduces no representation selector, attached
value authority, new physical reader, or additional unsafe kernel. Existing
layout, provenance, rollback, retirement, fault, and Miri obligations cover
the enlarged header and its typed metadata lifecycle. The literal identity
differential must pass before accepting the integrated authority.

The selected layout retains ADR 0041's exact semantic contract:

- one VM term domain and one nonwrapping owner generation;
- one distinct nonwrapping lexical-scope clock in 5b;
- one distinct nonwrapping `DescriptorSlotGeneration` for every cold
  descriptor slot in 5b;
- exact direct-space and cold-section descriptors;
- complete qualified descriptor payload installation before a reference can
  name that slot;
- exact-start and boxed-or-cons shape validation before projection;
- higher-ranked execution and collection scopes;
- complete typed root enumeration and rewriting; and
- consuming retirement with no pointer, reference, or receipt surviving the
  allocation.

B5 is a private foundation representation. Its fields, offsets, descriptors,
and raw addresses are not a public Rust API or persistent artifact format.
Slice 5b contains no `RegionAttachment`, attachment occupancy,
`AttachmentGeneration`, publication guard, or attached receipt. Its third
clock is the neutral `DescriptorSlotGeneration`: owner generation, scope epoch,
and descriptor-slot generation qualify every cold payload and reference
independently of attachment. Slice 5c may extend that neutral slot-generation
law only after selecting an attachment schema and its publication, tracing,
retirement, and reuse authority from fresh evidence.

### The raw kernel closes durable-owner correctness before cutover

The production kernel is admitted only after its complete owner lifecycle is
proved against the safe semantic oracle. Layout construction is fallible and
finishes before allocation. Partial initialization owns an exact initialized
range ledger and can drop only those ranges. Publication consumes the fully
initialized draft in one non-failing step. It must also cover:

- checked allocation and alignment of the complete coallocated layout;
- initialization that cannot publish a partially formed owner;
- projection derived from the live allocation's provenance, never from an
  integer-to-pointer reconstruction;
- fallible stopped-growth preparation before a single non-failing publication
  step;
- stopped relocation that allocates and initializes the destination while the
  old allocation remains authoritative, rewrites and validates every root and
  interior, swaps once, then retires the old allocation;
- injected failure at every allocation, initialization, growth, rewrite,
  prepublication, and teardown boundary;
- rollback before the swap that retires the partial destination and leaves the
  old allocation, roots, three clocks, qualified descriptor references, and
  logical geometry unchanged;
- no fallible work after the swap other than terminal fault observation;
- panic containment that leaves one visible terminal owner and cannot strand
  published storage outside retirement accounting or quarantine it forever;
- close, drop, and exhaustion that each terminalize exactly once; and
- accounting from physical allocation through the final deallocation,
  including transient duplicate bytes and allocator-observed usable bytes.

The live owner retains the exact allocation layout needed for deallocation.
Teardown never reconstructs deallocation authority from possibly corrupted
payload bytes. An invariant failure may be reported or terminate the process,
but cleanup still owns the allocation and cannot convert corruption into a
leaked quarantine. No reference or raw address crosses relocation or final
deallocation.

Miri exercises the actual B5 allocation, projection, growth, relocation, and
drop kernel. Property tests compare the real kernel with the safe layout and
stopped-relocation oracle. Real pinned-OTP fixtures prove every BEAM-visible
holder and operation changed by Slice 5b.

Structural necessity selects the representation. Performance evidence still
guards the production cutover: B5 may not regress representative process and
message throughput, and its 10K and 100K process density rows must satisfy the
accepted C1 bounds. The density packet is rerun against current main immediately
before production authorization. Historical 72-byte `ProcessHeap` and
784-byte `Process` figures predate the binary-vheap policy fields and cannot be
used for admission. A neutral local timing result does not reject a foundation
that removes an allocation and establishes the only conforming owner law.

### Every valid BEAM graph remains admissible

Slice 5b is not permitted to narrow BEAM data. Any graph accepted by the
pinned OTP and current DREAM boundary must remain representable at every
migrated and durable boundary. Allocation exhaustion may return its exact
typed BEAM-compatible failure, but a valid graph cannot be rejected as an
unsupported B5 shape, family, depth, size, map, binary, or sharing pattern.
An unmigrated family therefore needs its exact owner-level descriptor before a
boundary that can carry it switches.

Root and interior rewriting covers the complete inventory, not only X and Y
registers. It includes interpreter banks and frames, heap and collector roots,
process dictionary and exception state, pending apply and yielding state,
resident mailbox and signal state, stopped continuations and completion
recipes, direct young and old object fields, descriptor resident children,
and every exact external or literal edge named by the holder inventory. The
old allocation remains live until all starting loci and interiors validate
against the destination.

List, tuple, fun, map, binary, identity, literal, resource, and deferred-family
graphs preserve DAG sharing and the current equality, ordering, hashing,
iteration, and ETF semantics. In particular, atom identity remains canonical,
and the existing persistent HAMT preserves exact mixed numeric key equality,
signed-zero behavior, atom ordering, collision routing, duplicate policy,
iteration order, and independent key and value backing retirement. B5 cannot
replace those semantics with tree-only copying or address identity.

`ProcessHeap` also preserves the complete binary-vheap policy as five exact
words: `min_bin_vheap_size`, `bin_vheap`, `bin_vheap_size`,
`bin_old_vheap`, and `bin_old_vheap_size`. Collection thresholds, promotion,
full-sweep reset, spawn and `process_flag/2` updates, and owner-routed
introspection retain their pinned-OTP behavior. `process_info/2` continues to
report `min_bin_vheap_size`; `garbage_collection_info` continues to report the
young and old retained sizes and limits. Those fields are included in the
fresh density measurement rather than dropped or hidden in unaccounted cold
state.

### Slice 5b closes every reachable durable holder

The holder cut is a correctness closure, not only the list, tuple, signal, and
resident-mailbox subset that prepared the representation. At the 5b switch,
every reachable boundary stores one `ExecutionWord`, one canonical exact
Fragment, or one family-specific named owner with an exact manifest and
scanner. No production boundary retains generic `OffHeapTerm`, an owning
`Term` carrier, or an owning-`Term` conversion authority.

The connected cut includes:

- interpreter operands, X and Y banks, stacks, roots, exceptions, apply and
  yield state, stopped continuations, scheduler banks, native-completion
  recipes, and process metadata;
- literal pools and operands, module and loader metadata, debugger and tracing
  state, registry values, process dictionaries, and configuration terms;
- spawn intents and replies, host requests and replies, public `OwnedTerm`
  ingress and egress, Rust callbacks, native inboxes, and scheduler I/O and
  completion records;
- distribution staging, ETF encode and decode, timers, ports, sockets,
  resources, signals, aliases, links, monitors, and exit and down reasons; and
- ETS, persistent terms, code-server retained values, and every other durable
  owner named by the holder and detachment inventories.

The public Rust API may continue to expose natural `OwnedTerm` values. Its VM
adapters consume them into a receiver heap or canonical Fragment and produce
them from exact borrowed or detached owners; the public type never becomes a
hidden VM carrier or a route back to the old owning `Term` representation.
Unmigrated term families use exact owner-level descriptors before any one of
these boundaries can carry them.

After 5b, C2 may improve Fragment sharing, adoption, integration, chunking,
and placement policy. It cannot retain a generic detached owner, old
owning-value conversion, or unconverted durable boundary as a later
correctness task.

### ADR 0009 gains one canonical-foundation exception

The B5 kernel is the canonical storage representation, not a swappable
algorithm. It therefore follows the same narrow policy class as the canonical
tagged-word kernel selected by ADR 0013:

- unsafe code is confined to one audited private module;
- the crate keeps `unsafe_code = "deny"` outside explicit module allowance;
- safe wrappers expose only owner-scoped operations whose preconditions are
  established before entering the kernel;
- Miri, property, fault, provenance, allocator, density, and pinned-OTP
  evidence are mandatory; and
- there is one production implementation, not a feature-selected safe and
  unsafe pair.

This exception does not weaken ADR 0009 for a collector, arena, growth
heuristic, dispatch method, mailbox algorithm, or other replaceable
algorithm. Such work still needs a safe peer, a specifically named per-crate
feature, representative evidence meeting the ordinary threshold, equivalent
behavior, and both CI configurations. Evidence from B4, the legacy arena, or
the tagged word does not transfer to a later algorithm.

### One temporary HRTB root shim has an exact end

The only temporary root bridge allowed in the 5b train is the existing
higher-ranked `CompatibilityRootScanGrant` and
`RootScope::with_compatibility_root_scan` path. It remains state-free,
thread-bound, non-cloneable, and unable to trace interiors, publish
quiescence, or own a term. This contract commit gives the already-existing
seam its ADR 0048 marker and ledger row before changing callers.

Its deletion gate is exact: production `RunLease` is the sole mint for
`RegionRootAdmission`, and `LegacyRootsetAdapter`,
`CompatibilityRootScanGrant`, `RootScope::with_compatibility_root_scan`, and
the owning-`Term` root visitor have zero non-test references. The shim and its
ledger row are deleted in that same coherent commit. No second root adapter is
permitted.

### Slice 5b is one direct production cutover

Implementation may prepare B5, fixtures, counters, and holder conversions
while they remain unreachable. The production switch follows ADR 0048 and is
the atomic Slice 5b boundary from ADR 0041. It changes together:

- `ProcessHeap` and the sole `RegionSetOwner` placement;
- every running and stopped arbitrary-term holder to `ExecutionWord`;
- safe young and old storage, roots, and collection adapters;
- list and tuple construction, projection, comparison, hash, format, ETF,
  relocation, and boundary conversion;
- the complete V1a detached signal, completion, reply, and mailbox carriers;
  and
- the heap-only resident mailbox schema.

The same cutover removes owning-term native authority. The production
`legacy-owning-term-abi` composition and owning callback, frame, spill, helper,
argument, return, and exception paths are deleted. This ends ADR 0024's current
default-on legacy execution era: the shipped executable no longer enables a
legacy generated route by default, and an existing `unsafe-jit` feature name
or compiler tool grants no replacement admission. `LegacyOwningAbi12` may
remain only as a rejection-only persistent tag for stale objects. It cannot
compile, bind, publish, or execute after 5b.

Every generated route selects the interpreter until C3 has completed the
resident cutover, production `RunLease` is the sole execution authority, and
ADR 0050's initial C5 packet selects and proves an execution-word-safe product
and minimum local-region statepoint contract. That replacement product is
initially default-off and inherits none of ADR 0024's evidence. Enabling it by
default requires its own ADR 0009 evidence and an explicit later default
decision. The residual legacy tag is deleted when the new product opens and
the stale-artifact rejection window closes.

Every runtime and public ingress in Slice 5b installs a detached compound by
copying it into the receiver's heap. The resident mailbox value in 5b is
exactly `Heap(ExecutionWord)`. It has no dormant `AttachedFragment` enum arm,
tag, constructor, or size cost. Slice 5b also completes descriptor tracing,
retirement, and reuse under the neutral three-clock law.

#### Same-owner direct-copy boundary

Select a bounded direct-copy implementation for ordinary same-owner local
delivery. It may copy from the original sender's lexical graph loan directly
into the receiver's nonmoving heap tail, removing intermediate Fragment
sealing and one graph copy. This does not attach source storage or share the
sender's mutable graph. The result remains `Heap(ExecutionWord)` under the
original receiver authority. This scoped exception to detached ingress opens
no cross-owner word carrier and no attachment schema.

The complete producer and consumer must reserve the original arrival credit,
ordering, priority and sequential-trace metadata before copying. A target-local
placeholder owns the copied word and enters the receiver's canonical root
inventory before either body loan ends. Earlier arrivals retain their order.
Target close, alias semantics, tracing, source or destination refusal and
publication failure retain their original retirement and rollback laws. A
capacity or moving miss publishes no target word and uses the unchanged
detached fallback. The source remains visitable and unchanged through refusal.

This selects an implementation boundary, not a qualified production switch.
It requires actual distinct-body borrowing under the original C3 owner,
complete arrival and root custody, collection and close proofs, real BEAM
delivery and trace compatibility, and measured same-owner message recovery.
The direct path must not create another resident execution token, root bag or
heap owner. Nonlocal delivery retains detached ingress. Placement selects no
copy-versus-attachment policy because both paths install a receiver heap copy.

Slice 5c is a separate later decision and possible authority opening. Only
after attachment-aware major or explicit full tracing, typed quiescence,
receiver-exit cleanup, attached retirement and slot reuse, stale-generation
rejection, fresh current-main layout, and density evidence pass may it select
whether to replace the heap-only mailbox value with a closed heap-or-attached
schema and open public and inbox zero-copy attachment. Any selected occupancy
extends the same neutral
`DescriptorSlotGeneration` qualification law. Slice 5c does not preserve a
heap-copy versus attachment runtime selector; placement is one measured policy
under the same B5 owner if attachment wins.

### The tournament is deleted before production

The B4 raw control, candidate enum, candidate selector, tournament feature,
benchmark-only constructors, and any facade forwarding are deleted. The same
deletion removes candidate report and session types, the B4 hot-ledger and
observation surface, corruption quarantine, attachment-initialization evidence
scaffolding, and production-ineligible fault controls. Current selected-B5
property, fault, release, and Miri tests remain. Repository history retains the
comparison rationale, but no tournament runtime or documentation surface
remains.

Rollback returns to the coherent pre-5b revision. It does not keep B4 or the
legacy owner available in a production build.

## Original consequences

- C1 has one physical owner law and one allocation target for each process
  heap.
- The selected representation optimizes process density without making an
  internal layout part of the Rust SDK.
- The unsafe review is concentrated in one unavoidable foundation kernel.
- Safe collectors remain possible over the same representation, while later
  unsafe algorithms retain ADR 0009's ordinary evidence burden.
- Slice 5b is wide because a partial holder conversion would create two value
  movement and lifetime laws inside arbitrary BEAM graphs.
- C2 begins with every reachable durable holder already closed. It optimizes
  Fragment policy and storage without preserving `OffHeapTerm` or owning-Term
  conversion authority.
- Slice 5b pays no dormant attachment-arm size or branch. Zero-copy Fragment
  attachment remains blocked until its distinct 5c trace, quiescence,
  retirement, reuse, and density proof closes.

## Alternatives rejected

- **Keep B4 as a production control.** It preserves a structural cost and a
  second representation solely for comparison.
- **Ship a runtime representation selector.** Feature unification and mixed
  holders would make ownership depend on composition rather than type.
- **Require a conforming safe physical peer.** The safe tournament establishes
  that the mandatory physical contract has no such peer. Requiring one would
  either fabricate equivalence or weaken the selected density and provenance
  laws.
- **Open zero-copy attachment in Slice 5b.** That would admit a second resident
  ownership path before full tracing, cleanup, retirement, and reuse exist.
