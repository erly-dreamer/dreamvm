# Execution words, heap ownership, and detached values

Status: Current for the C1 ownership contract. Physical optimization is governed
by the [runtime delivery plan](../../plans/runtime-architecture-ceiling-removal.md).

## Current implementation and target

Ordinary VM storage uses inert ExecutionWord values under a process-owned B5
RegionSetOwner. Registers, frames, mailbox values, exceptions, continuations,
and metadata holders expose complete typed roots. Canonical Fragments and
exact literal/external owners provide detached storage. Public Rust uses scoped
views or explicit owned boundary values.

The old owning Term, generic OffHeapTerm, arena collector, and representation
selector are removed. The current mailbox is heap-only and Fragment ingress
copies into it. Optional immutable backing or attachment is not an available
public feature. Same-pid interpreted Rust apply uses the existing process owner and complete
roots. Bounded native execution does not qualify arbitrary generated-term
frames or all future mixed-language native consumers.

C1 establishes ownership and deletion, not performance recovery. The
[C1/C3 lessons](../../perf/c1-c3-recovery-lessons.md) explain why current consumers
still require redesign. The [operation-cost contract](../runtime-operation-costs.md)
guides that work without restoring owning values to execution slots.

## Word and access law

ExecutionWord is private 64-bit inert storage. Copy and drop perform no retain,
release, allocation, trace, or family dispatch. Send/Sync bits are not permission
to read a graph or execute a process. Projection requires the exact live owner
and lexical authority.

Current direct process words use owner-qualified addresses. Access checks
range, alignment, exact object start, and cons or boxed shape. Cold references
check owner generation, lexical scope, nonwrapping descriptor-slot generation,
kind, extent, and actual payload before projection. A copied word is not a
root, pointer provenance, or storage lifetime.

Lexical readers can reuse a qualified immutable source across selected reads.
Each child retains its exact source and payload validation. Readers end before
invalidating mutation, collection, suspension, or handoff. Avoid scanning
unrelated storage to observe one child or rebuilding a whole semantic schedule
for a bounded scalar operation.

Canonical atom, pid, ref, port, and node identity remains in erly. In-VM packing
wraps it. Literal values qualify exact activated VM and module generation;
source-byte equality cannot stand in for that ownership.

## Heap and typed descriptors

One process heap owns mutable direct storage and typed cold payloads. Cold
payloads may retain exact binary, resource, identity, magic, fun, map, record,
match-context, bignum, or other declared family ownership. Resident children are
execution-word slots. Immutable children have exact Fragment or literal
origins. An arbitrary Rust container is not inferred as a root inventory.

Install a complete payload and its generation while unreachable, then permit
references. Retirement or slot reuse requires complete reachability evidence;
a live descriptor cannot retire beneath a qualified word. Generation exhaustion
fails without wrap. Weak literal-origin metadata preserves required physical
aliasing, contributes no root or backing pin, and is rewritten or removed by
collection.

Current RegionSet storage uses safe initialized Young and Old word/start
buffers and typed cold records. The raw coallocated kernel selected by
[ADR 0049](../../decisions/0049-coallocate-the-production-region-set.md) is
retired. Its historical exception is not current implementation or reusable
unsafe permission. Physical changes follow the runtime delivery plan and
current consumer measurements.

Direct capacity, cold slots, record bytes, and shape support are distinct
construction resources. Measure the exhausted resource before choosing growth.
Investigate fitting and storage-preserving operations first. A larger reserve
which moves cost into footprint or later collection is not free.

## Construction, collection, and failure

Prepare all fallible work before irreversible mutation. A fitting write uses
the original owner and reserved destinations. A moving transaction retains the
old owner, enumerates complete roots, initializes and validates a candidate,
rewrites roots and interiors, publishes once, and retires the old allocation.
Refusal preserves source roots, aliases, counters, and ownership.

Current collection uses the safe RegionSet storage core. Minor
collection retains old objects and promotes only prior young survivors. The
direct survivor-prefix ordinal and separate cold allocation age survive
stopped growth; fresh imports and construction remain young. Full collection
and hibernation reset ordinary retained data to young survivors, while retained
attached Fragment allocations remain Fresh and typed Area support follows its
normal age rules. Minor retains the
existing Old backing and cold slots while preparing Young survivors and
promotions. Exact generic root attribution may trace Old graphs separately;
those query marks do not drive Minor forwarding or retirement.

Full collection covers all relevant heap and cold edges before reclamation and
reuse. Resources, binary leases, literal-area bindings, and manifests retire
exactly once. Failed or panicking preparation never exposes partial storage or
loses cleanup authority. No panic crosses an unaudited generated boundary.

Logical heap and binary-vheap policy, process introspection, thresholds, and
resource semantics are pinned-OTP contracts. Remaining max-heap geometry, cold
occupancy and construction cadence are named in the
[GC scope](../../crates/dreamvm-gc.md#collection-and-sizing). Layout and collector proposals
report pause tails, peak/simultaneous space, retained capacity, shrink, backlog,
and final-owner release. Changing fullsweep policy to improve a diagnostic is
not recovery of the original workload.

## Canonical detached ownership

Fragment is the transferable immutable graph owner. Its distinct private
FragmentStorageWord has no mutable process-direct or interpreter-control
state. A complete graph has exact roots, bounded iterative traversal, object
and edge coverage, valid manifests, alias handling, and one sealing/retirement
law. External leases retain their original identity and allocator attribution.

Ownership moves through build, seal, transfer, installation, cancellation,
and final-owner drop. A family cannot hide a mutable process pointer in a
shared interior. Valid BEAM graphs remain admissible within documented resource
bounds; tree-only copying is not a substitute for DAG and alias semantics.

Current heap installation copies canonical detached roots under the receiver's
complete inventory. Retaining immutable backing in the mailbox or adopting
segments is an open physical choice. It needs correct roots, integration,
escaped-subterm lifetime, receiver close, reuse, memory, and tracing before it
replaces the current control. No second unread queue or old owning-Term backend
is introduced.

## Roots, holders, and manifests

A root belongs to the layer holding the value. Enumeration names every running
or parked register, frame, message, exception, prepared operation, native
continuation, and mutable descriptor child which can survive moving work.
Prepared cursors remain real rooted holders across service turns. Exact owned
Fragment and external payload roles are independently retained, not treated as
hidden process words.

The collector rewrites actual mutable root slots and every affected interior.
Root counts alone do not prove coverage. A scheduler stack or capacity extent
is not a conservative fallback root set. Native materialization derives from
its descriptor and code binding; arbitrary Rust stacks and futures are opaque.

Manifests join each immutable external edge to its exact owner, bounds, VM and
identity provenance, and lifetime. Publication, import, and retirement do not
run through untyped parallel ownership tables. Physical memory is charged once
to its real owner; shared imports do not recharge backing to every recipient.

The [holder inventory](execution-word-holder-inventory.md) and
[production cutover inventory](slice-5b-production-cutover-inventory.md) retain
concrete holder coverage. Crate scopes and current code own exact private
schemas. Adding a new persistent holder updates its visitor and failure/drop
consumer in the same change.

## Rust and mixed-language execution

TermRef and borrowed slices cannot escape their lexical owner. OwnedTerm,
owned Rust values, and resources cross explicit boundaries. Public ergonomic
ownership is distinct from inert VM execution storage.

Same-pid apply publishes the parent and all retained roots before child GC,
yield, or receive. It does not pin a mutable heap borrow on a parked Rust
thread. A generated parent retains its exact descriptor and code lease; an
interpreted child does not need native text. See the
[process contract](../process/rust-beam-process-convergence.md) and
[statepoint design](../native/native-statepoint-kernel.md).

A borrowed leaf can avoid general publication when its bounded work cannot
move, suspend, or escape and its effect/failure facts are exact. That exception
is not permission to execute arbitrary BEAM under a live Rust borrow.

## Safety and qualification

Term and RegionSet storage use safe Rust and forbid unsafe code in their
current implementation. A new raw representation or swappable unsafe
algorithm needs its own applicable decision, feature boundary and required
measurement/safety validation. Retired kernels supply no reusable permission.

Use focused real-fixture and ownership controls for prototypes. A retained
physical change closes exact roots, source-preserving failure, aliases,
retirement, allocator attribution, complete consumer behavior, and measured
resource/performance effects. Complete producer and consumer cutovers remove
the superseded implementation; history preserves rollback without a second
runtime selector.
