# Conditional runtime extensions

The [runtime delivery plan](runtime-architecture-ceiling-removal.md) owns the
shared Rust interop and performance path. This page keeps conditional work
outside its critical path. There is no universal checkpoint which must close
before a measured heap, mailbox, or call-cost problem can be addressed.

Reprioritize an entry when it becomes a concrete dependency of the current
consumer or a leading measured cost. Otherwise keep it out of the runtime.
Existing source and dated evidence retain historical rejected candidates.

## Remaining term-family representation work

C1 removed owning terms from execution storage. Some families still use typed
cold descriptors rather than the candidate compact physical forms below. That
ownership cut does not finish their layout or eliminate their allocation and
projection costs. Keep this work explicit, ordered by a current consumer rather
than requiring every family to migrate before interop or broader native work.

| Family | Candidate improvement and contract to preserve |
| --- | --- |
| Float and bignum | Compare inline scalar/digit storage with current cold ownership; preserve numeric equality, order, hash, ETF, and forced-GC behavior |
| Pid, port, ref, and magic-ref shell | Compare compact immediates or fixed headers without forking erly identity or losing VM provenance and payload leases |
| Flat map and HAMT | Remove redundant shells, snapshots, and conversion work while preserving canonical keys, ordering, sharing, cross-VM rebuilding, and complete child scanning |
| Fun and native record | Compare a compact shell with declared term slots; preserve captured roots, field order, logical fun identity, and invocation-time code authority |
| Binary, bit binary, resource, and magic payload | Compare shallow headers and exact payload-level leases; preserve subterm retention, accounting, and once-only finalization |
| Match context | Simplify only with a complete cursor, source-binary, uniqueness or pinning, suspension, and collector lifetime contract |

These are candidates, not mandated layouts. Start with the highest attributed
family; float and bignum are a useful small first comparison when no workload
selects another. Constructors, reads, scanners, copying, comparison, hashing,
ETF, literals, messaging, and Rust conversion must agree before a family
switches. Delete its superseded descriptor and adapters at that boundary.
Do not recreate the removed Term or OffHeapTerm owners to stage the work.

## Heap and fragment policy

The preserving minor collection and the immutable literal range are selected
by the [performance plan](otp-performance-gap-closure.md) as S5. The entries
below remain conditional.

Measure construction, cold record capacity, collection, integration, and
immutable mailbox backing through the [operation-cost design](../design/runtime-operation-costs.md).
Start with the safe RegionSet core, independent initialized word/start buffers,
typed cold seats and heap-copy ingress. Keep one logical owner and exact roots
while investigating fitting and preserving paths. Physical Old preservation is implemented. Young-only Minor, complete S5
semantics and performance recovery remain open; compare backing policies only
when they address an attributed cost.

Optional Fragment attachment must close its canonical roots, trace,
quiescence, receiver exit, reuse, manifest, alias, and memory laws. An opaque
retained fragment is not a traced process owner by itself. Sharing remains
immutable; escaped subterms and large backings must have bounded retention.
Changes cannot reinterpret generated root meaning silently.

Construction size classes, chunking or segments, promotion and full-collection
cadence, remembered sets, shrink, and tiny inline messages remain available
ideas when their measured cost warrants a small comparison. They are not a
list of optimizations to implement. Keep heap-copy ingress as the control and
report pause tails, escaped-subterm retention, and peak/simultaneous space.

## Broader native coverage

In-slot continuation, walkable native frames, link cells and the per-VM helper
table are selected by the [performance plan](otp-performance-gap-closure.md) as
S4. Coverage beyond that product follows the rules below.

Grow from complete source-attributed operations, using the same interpreter
and interop consumer. Prefer a hot term-bearing call or transaction over a
count of newly supported opcodes. A slow or cold definition may stay
interpreted. New operations use the shared statepoint, effect, root, and
binding contracts.

Stop when helper traffic or publication absorbs useful native work, metadata
has no dynamic consumer, compilation causes application regressions, or
fairness changes. AOT and JIT share lowering and logical reconstruction; their
machine bytes need not match.

Shared AOT/JIT lowering, type/shape facts, guarded specialization, deoptimization,
and profile feedback remain part of this work. Verified semantic facts may
remove checks; observed types need guards and exact resume after failure.
Report compile cost and text/metadata growth with execution gains. Do not grow
a profile system until a real definition needs it.

## Running bank and compact-spill policy

The logical register and root contract is independent of physical bank size,
spill encoding, and pooling. Use the consumer's actual extent distribution.
Running state is scoped to execution; parked state belongs to the process.
Do not retain a maximum native frame in every process or a scheduler pointer
inside a suspended continuation.

Compare exact unpooled storage first. Add pooling only for measured allocation
cost, with explicit local/remote return and final-owner accounting. Delete
losing encodings and duplicate banks.

## GC-only stack-map hybrid policy

Explicit descriptor-selected root publication is the initial control. Backend
stack maps may replace physical stores for a proven transient GC call whose
machine frame remains active. They do not replace logical descriptors,
non-root reconstruction, effect phase, or process-owned suspension and reentry.

A candidate qualifies the pinned backend and target, every mapped root,
rewrite and reload, panic/unwind, binding lifetime, and actual removed work.
If spill or discovery overhead absorbs the gain, remove the candidate.

## Interrupt publication and poll policy

Preserve typed interrupts, reductions, and a verified work bound between
observations. Compare publication, caching, and cadence only when current
polling is a measured owner. A remote request never mutates unpublished
register state. Changing cadence must preserve exit, tracing, reload, yield,
and supported scheduler progress.

## Execution engine and native call tournaments

The native call convention for linked calls is S4's, not a tournament.

A different physical engine or call convention is justified by a current
consumer and one unresolved cost. Compare against the current executor using
the same semantic continuation, roots, bindings, exceptions, and interrupts.
Bound machine-stack use; no machine frame owns a suspended process.

Keep a small candidate, measure complete work and density, and delete losing
adapters. Do not build several engines or an ABI framework in anticipation of
an unmeasured future need.

## Maps and selective mailboxes

Use actual key and receive distributions to choose map layout, immutable
sharing, or an index for long selective mailboxes. Keep ordinary short FIFO
receives inexpensive. Canonical order, exact numeric equality, hashing,
priority, signals, save positions, timeout, and escaped-subterm lifetime remain.

Reuse the one mailbox contract across homes. A native payload is an optional
representation within that queue with a reliable canonical projection. It
never becomes a hidden unread queue or a prerequisite for same-pid apply.

## Placement, balancing, and NUMA policy

Correct supported online-scheduler changes and consuming resident transfer are
shipping requirements when the runtime exposes those operations. Optimization
of balancing, affinity, and NUMA placement follows actual imbalance or remote
memory cost. Placement does not mint ownership or steal a resident without the
owner's quiescent transfer.

Keep fixed residency as an attribution control, preserve pinning and
thread-affine destruction, and measure useful throughput and migration cost.
Raw migration count alone is not a causal verdict.

## Many-VM fleet mode and host text sharing

Keep the common one-VM path efficient and VM identities, process state,
registries, and code bindings isolated. Host-wide immutable text sharing is
optional. It cannot merge generation lifetime or retain an activation lease
for a suspended process.

Only add fleet scheduling or eviction policy for a real deployment or measured
idle/thread/text cost. Qualify close, wake, reclaim, and one/two-VM controls.
Do not add common-path atomics or ambient current-VM discovery for a fleet
benchmark.

## Compact registries and erly extraction

Optimize a registry when its lookup, contention, or retained bytes dominate.
Canonical identities remain in erly. No parallel pid, ref, atom, or VM identity
is introduced for compact packing.

Extract a generic primitive only after production use and a second real
consumer justify its direct API. The move must add no hot conversion or owner
lookup. Keep DREAM-only scheduling and layout policy in DREAM.

## Public AOT and boot work

AOT remains an internal inspection and assembly capability until a supported
platform, packaging, generation, fallback, observability, and lifecycle
contract demonstrates user value. It consumes the same VM-local native service
and statepoint contracts. Linked raw text is not an ownership alternative.
The [AOT design](../design/native/aot-compilation.md) owns the existing
compiler and inspection boundary.

Keep the measured stored-archive boot choice. Do not reopen the rejected
BootImage path or dormant producer cleanup merely because native execution is
being optimized. Measure startup as its own workload.
The [boot design](../design/boot-startup.md) preserves that decision; useful
dormant-carriage cleanup remains a small backlog item.

## Entry and completion for a conditional change

Name the consumer, current cost, smallest candidate, relevant semantic/resource
controls, and stop condition. Reuse existing evidence and code. Promote only
when the complete operation justifies it, update the owning contract and
public docs where needed, and delete the superseded implementation at cutover.
No entry requires its own repeated full suite, permanent selector, new receipt
hierarchy, or benchmark framework during a reversible prototype.
