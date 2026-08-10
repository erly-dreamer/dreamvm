# Term-heap legacy family bridge

Status: temporary V0 production scaffolding. No constructor, execution word,
clone, drop, trace, or collector behavior changes in this packet.

## Decision

The `term-heap-kernel-migration` build now has one exhaustive deletion ledger
for every current `Term` family. A zero-sized `LegacyFamilyBridge` classifies
the existing owning representation. `ProcessHeap` creates a fresh branded
`FamilyMigrationScope` for one callback and admits move-only process or
detached owners. The bridge cannot accept a raw word, construct a migrated
word, or select a second heap authority.

The public term API and every production constructor remain on the current
representation. These types are doc-hidden, feature-gated transition proof.
They are deleted with the last legacy owning family.

## Exhaustive family ledger

The tagged kernel matches the primary tag and every `Boxed` variant directly.
Adding a physical payload variant therefore fails compilation until the ledger
classifies it. A second exhaustive match invokes one private marker trait for
every legacy family. Migrating a family removes that marker implementation,
which makes any stale legacy classifier arm fail its trait bound.

| Obligation | Exact current families |
| --- | --- |
| No owner | Small integer, atom, nil, and non-value immediates |
| Owning word only | `BigInt`, `Float`, ordinary `Ref`, `Port`, and `Pid` |
| Mutable child-slot trace | `Cons`, `Tuple`, flat `Map`, `Fun`, and `NativeRecord` |
| Future binary manifest | `Binary`, `BitBinary`, and `MatchContext` |
| Future resource manifest | `Resource` |
| Future magic manifest | `MagicRef` |
| Detached only | `HamtMap` |

The external classifications name the lease kind that a later non-owning
descriptor must acquire. This packet does not attach a production manifest
table, allocate per-process attachment state, or claim that a lease already
exists.

## Heap authority and admission

`ProcessHeap::with_family_migration_scope` mutably borrows its private
zero-sized migration authority and creates a fresh invariant brand for its
callback. Every admitted wrapper carries that brand. It cannot escape the
callback or enter a different heap's scope, and no other mutable heap operation
can run until the callback ends. The term adapter itself is also zero-sized.
`ProcessHeap` remains 112 bytes on the supported 64-bit target, and the
existing composition check retains the 824-byte safe `Process` baseline. The
five binary virtual-heap policy words account for the 40-byte increase from
the historical pre-vheap controls; the zero-sized bridge authority adds none
of it.

An immediate is rejected because it owns no legacy storage. A process HAMT is
also rejected, returning the identical unconsumed owner. Its structurally
shared interior is immutable and cannot expose a future process pointer for
rewriting. Only `OffHeapTerm` admission accepts a HAMT, and the resulting
detached wrapper names `DetachedLegacy` as its future manifest obligation.
That wrapper has no process child-trace operation.

## Ownership and unwind behavior

Process and detached wrappers are move-only, branded, and remain one word wide.
Clone and explicit release route through exhaustive family dispatch on the
matching heap scope, making transitional owner work visible to later counters.
Neither operation replaces ordinary Rust destruction. Each wrapper directly
contains its `Term` or `OffHeapTerm`, so normal callback exit and unwinding drop
the owner exactly once without `ManuallyDrop` or an unsafe teardown protocol.

Focused resource tests pin owner cardinality across explicit clone and release
and across a forced unwind. Rejected admissions return their input without
cloning or consuming it.

## Mixed-graph trace proof

The process trace visits every rewritable child slot of each ordinary legacy
container:

- cons head and tail;
- every tuple element;
- every flat-map key and value;
- every closure environment value; and
- every native-record field value.

Leaf owners expose no term slots. HAMT is rejected instead of silently treated
as a leaf. The callback receives a bounded mutable borrow, and a compile-fail
test proves that a child reference cannot escape the callback or heap scope.
This gives the later collector both directions of the mixed-graph contract:
new objects can retain an explicit legacy owner, and old mutable containers
cannot hide a moved new-family child from rewriting.

## Focused verification

The feature-gated tests cover every physical family, exact obligation groups,
all mutable container slots, immediate rejection, identical-owner HAMT
rejection, detached HAMT admission, resource owner cardinality, unwind drop,
wrapper and heap layouts, detached `Send + Sync`, and compile-fail brand,
authority, and child-borrow violations.

The build composition matrix remains:

```console
just term-heap-kernel-matrix
```

## Deletion condition

Each family migration removes its private legacy marker, classifier arm,
clone and release arm, and trace arm in the same series that deletes its old
owner. The adapter must shrink monotonically. It is deleted after the last
owning `Term` family crosses to the final non-owning word contract.
