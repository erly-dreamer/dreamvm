# Slice 5b production cutover inventory

Status: Current ownership coverage for the accepted C1 cut. Ordinary execution
uses the selected term, heap, and root authority on the C3 resident base.
New implementation order and revisable physical choices belong to the
[joint delivery plan](../../plans/runtime-architecture-ceiling-removal.md).

ADRs 0049 and 0051 select one coallocated B5 owner and the safe production
collector. The incompatible owning-term implementation, migration selector,
rejected B4 implementation, and attachment precursor are deleted. Repository
history retains the comparison. This inventory records the accepted authority
and the ownership, refusal, lifetime and resource contracts its consumers must
continue to preserve.

## Outcome

Every resident execution value is a non-owning `ExecutionWord`. Detached graphs
use canonical Fragment ownership or an exact named owner. Public `OwnedTerm`
is an explicit immediate or shared Fragment root, not a generic VM carrier.
There is no generic `OffHeapTerm` conversion authority or mixed-holder backend.

The [term and heap migration design](term-heap-kernel-migration.md) retains
historical prerequisite proofs and their experiment links. The
[execution-word holder inventory](execution-word-holder-inventory.md) records
the holder contracts. Current crate scopes describe the live implementation.
Any newly discovered valid-graph, scanner, or terminal defect is a correctness
repair of this authority, not permission to restore an old owner.

## Exact heap and root replacement

`ProcessHeap` embeds the sole B5 `RegionSetOwner`. The selected safe collector
and moving installers consume the scheduler's complete typed `RootInventory`.
Running admission comes from exclusive `RunLease`; stopped and zero-root paths
use their exact typed authorities. The old young and old owning-term vectors,
`HeapRegions`, `LegacyRootsetAdapter`, and compatibility root-scan shim are
deleted. No parallel owner or fabricated empty inventory substitutes for a
complete root proof.

Owner generation, lexical scope epoch, and nonwrapping
`DescriptorSlotGeneration` qualify cold payloads and references independently.
Projection validates domain, owner, publication, kind, bounds, start, and shape.
Moving transactions preserve source authority and original roots until one
validated commit. A nonmoving result requires exact retained qualification and
must not mutate the heap or advance its movement epoch.

External payloads retain their concrete leases in the selected owner or
manifest. A slot publishes its complete payload before a reference. Exhaustion,
rollback, collection, and teardown retain exactly-once retirement.

## Exact resident execution holders

Interpreter X and Y storage, stacks, dictionary, exceptions, apply state,
caught traces, pending writes, resident tokens, and mailbox values use word
slots under one process owner. Yielding continuations retain opaque root ids;
the interpreter's occupied slab supplies the words. Deferred builders enumerate
their resident roots. `Task` and cold process state own no second heap.

The inventory must continue to count and enumerate every occupied category
exactly once, including suspended and terminal states. A zero process-word root
count does not imply zero detached ownership.

### Cold process and synchronous handoff closure

Introspection items, I/O and introspection reply cells, system request ids,
distribution reply tags, and purge replies use exact detached ownership.
Serving, cancellation, routing refusal, target exit, and cell drop consume or
retire each owner once. Owner-exit draining preserves the sealed arrival
frontier and completes queued or folded introspection without opening a live
service on a terminal owner.

Removed mailbox values remain qualified temporary resident roots until their
consumer installs or consumes them. Exit delivery and completed-message batches
publish at the reserved original positions, preserving priority and signal
ordering on retry and refusal.

## Exact transfer and suspension holders

Staging, cross-scheduler signals, token labels, reasons, and arbitrary reply
payloads use `DetachedTerm`. Receiver admission heap-copies before resident
publication. Unique carriers move; explicit shared carriers retain one complete
backing and manifest law. Migration cannot transport a bare execution word.

Trap completion carries one consuming resume recipe. Mailbox await carries one
process-owned recipe with no mutable process-word roots. Fiber gather and eval
handoffs use their selected detached or public owned boundary values. Match,
timeout, interruption, cancellation, stale reentry, kill, close, installation
failure, builder rollback, and drop must conserve exactly one terminal without
request replay.

### Central native and interpreter protocol closure

BIF dispatch uses branded `BifArgs`, `NativeCall`, and the selected outcome
protocol. Cost inspection and direct process dispatch borrow qualified
arguments. Returns and exceptions install within their destination authority;
yielding and apply continuations retain scanned resident state. Trap and await
handoffs do not recreate raw owning argument or result slices.

One protocol serves direct, intercepted, process-aware, higher-order, resource,
port, and manual dispatch. Effect preparation and commit preserve OTP error
precedence and once-only effects across inventory retry and autoload.

## Fragment and family closure

Canonical Fragment backing owns its root group and exact manifest. Structural
seal proves coverage, reachability, shape, and bounded iterative work without
payload copying or swizzling. Root identity uses the complete segment and word
locus, not a historical attachment coordinate.

Tuple and cons storage is direct. Flat-map, fun, native-record, HAMT, numeric,
identity, binary, match-context, resource, and magic-reference values use their
selected direct or typed descriptor forms. Every resident child is scanned;
immutable ranges retain their exact owner. No descriptor hides an owning
`Term`, `OffHeapTerm`, `Any`, or raw process pointer.

Persistent maps preserve exact key semantics, representation-independent
comparison and hashing, independently retireable key and value cohorts, bounded
iteration, and final nested retirement. Resource retirement releases the exact
identity without invoking explicit close. Magic-reference storage preserves its
payload without invoking save or recovery during movement.

A non-final shared Fragment drop releases no manifest entry. Final-owner
retirement releases every retained entry once. Partial build, promotion, or
installation failure retires only acquired owners and leaves the original
source authoritative until the typed terminal.

## Public and runtime installation

`TermScope` and `TermRef` bind projection to a call and exact owner origin.
`BifArgs` projects lazily. `NativeCall` and `TermBuilder` provide explicit
destination authority; structural borrows prevent movement while alive.
`OwnedTerm` contains a portable immediate or an explicit shared sealed Fragment
root. Public egress and runtime ingress preserve that distinction.

The old raw-owner conversion methods and ambient owning call arena are deleted.
Heap-copy installation is the ordinary Fragment ingress. No runtime or public
constructor publishes an attached mailbox value.

## Literal, code, and non-native operation closure

Loader and IR values retain portable module provenance. Activation qualifies
literals, select tables, metadata, and record defaults against the exact VM and
module-generation owner before publication. Module returns and record creation
install through the destination authority. Activated-source qualification is
checked before installation. Weak origin metadata retains the exact activation
qualification, VM, and original Fragment object coordinate through selected
copying, collection, and same-VM Fragment transfer. Repeated roots and nested
subobjects reuse surviving physical aliases. This metadata neither roots a dead
resident value nor pins callable code or the original backing. Detached metadata
translates each copied object coordinate explicitly; it does not qualify a whole
detached backing as the original literal source.

Constructors, projectors, equality, ordering, hashing, formatting, matching,
and copying use the selected scoped word, Fragment, or literal authority.
Dense select indices preserve exact type matching. Compound comparison and
installation cannot recreate an owning-term adapter.

Generated JIT and AOT execution remains disabled. Passive lowering and object
inspection are available. Callable-generation ownership for interpreted funs
is separate from the deferred native binding and statepoint authority.

## ETF and VM transfer closure

ETF decode and VM transfer construct canonical owned graphs or install through
an explicit destination. Encoding borrows the exact projection origin.
Cross-VM transfer reclassifies local identities and manifest leases before
publication; it never reinterprets source words in a destination domain.
Same-VM sharing does not merge VM identities. Failure preserves the source and
retires partial destination ownership exactly once.

The generic `transfer_off_heap_term_to_vm` bridge is deleted. Multi-VM,
MagicRef recovery, external identities, malformed input, and destination refusal
remain required behavioral and ownership evidence for the selected path.

## Deliberate exclusions

The following work remains outside file 02 acceptance:

- Optional 5c attachment, only after fresh current-main schema, tracing,
  quiescence, cleanup, retirement, reuse, and density evidence.
- C2 Fragment and heap policy such as sharing, adoption, integration, chunking,
  growth, and placement; these cannot defer a missing correctness owner.
- Consuming owner-granted movement over the production C3 PID lifecycle,
  `ArrivalIngress`, `ResidentStore`, membership, and `RunLease` authorities.
- Same-pid Rust and BEAM process-home transitions, generated statepoints,
  native code binding, and later collector algorithms.

None permits an old carrier, alternate root mint, attachment arm, or unconverted
durable boundary in the ordinary product.

## Accepted authority contracts

The source switch and file 02 validation are complete. The ordinary composition
preserves these contracts:

1. Exact-domain, owner, publication, and three-clock validation; stale and
   foreign refusal; source-preserving movement and rollback.
2. Complete root count and visitation, including exception, yield, await,
   deferred builder, introspection, terminal owner, and taskless states.
3. Full valid-graph family coverage, alias preservation, literal-generation
   lifetime, and exact external-manifest acquisition and final retirement.
4. Once-only effects and completion terminals across retry, cancellation,
   close, owner death, failed installation, and hostile payload destruction.
5. Real pinned-OTP behavior for execution, signals, mailbox priority, BIF
   errors, ETF, cross-VM transfer, and public Rust boundaries.
6. Current heap-only density satisfies the unchanged guarded process-population
   cap. Retained-memory conservation includes exact physical B5 source and
   candidate extents, conservative simultaneous-space bounds, descriptors,
   maps, Fragments, finite shared backlogs, recipes, manifests, live-root
   decrease without backing growth and final release after owner death.
   Requested-block attribution does not replace physical cap or lifetime proof.
7. Deletion and feature-graph proof: one runtime authority, no compatibility
   root shim, no old carrier or collector, and generated entry still rejected.
8. Affected ownership and pinned-OTP checks, integrated gate, workspace nextest
   and serialized preflight validate the authority composition. Subsequent
   affected interpreter, CLI and lint checks and fresh guarded density qualify
   the complete cold match-spec owner correction, retaining unaffected
   preflight evidence.

The selected scheduler inbox lifetime laws preserve the same admitted source
and candidate through collection preparation, commit and original-source
retirement. Their gross-allocation overlap bound is conservative, not an exact
instantaneous peak or RSS observation. Finite shared-binary backlog and nested
map/manifest laws retain detached output after scheduler death and require
all scope-born allocation to balance after its final release. Live-root shrink
must not grow requested backing; ordinary full collection keeps its admitted
reserve rather than promising a comparative compaction ratio.

The fresh ordinary-product campaign uses the existing guarded density harness
at 10,000 and 100,000 workers with the unchanged 8 GiB cap and validation guards.
The [current density report](../../perf/runs/c1-origin-density-2026-10-09.md)
records that qualification. Historical lower proofs remain in the migration
design and experiment records; they do not substitute for the assembled
ordinary product's physical cap and ownership evidence.

Exact RSS peaks, general comparative backlog envelopes, shrink ratios and
further placement or allocation policy are unclaimed and separately governed
under ADR 0051. They do not defer a missing owner, weaken a concrete resource
cap or permit duplicate charge or incomplete final release. File 02 stops at
this boundary; the later work above remains separate.
