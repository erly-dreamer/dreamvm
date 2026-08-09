# Term root category seal

## Outcome

The first C1 Slice 5a packet replaces append-order root classification with one
representation-neutral category seal while preserving production `Term`
holders. It establishes the layout and observation seam needed by the later
owner-bound `ExecutionWord` adapter. It is structural evidence, not a timing
claim or collection-completion proof.

## Implemented shape

`RootCountPlan` assigns every root category exactly one mutable-slot or typed
zero disposition. `RootCategorySeal<Word>` then:

- reserves one exact flat allocation;
- consumes one mutable provider enumeration;
- places slots into category-major ranges;
- rejects extra slots, missing slots, unclassified categories, and missing
  typed zero authorities before collection;
- retains the complete typed zero bundle through collection; and
- hands the current Term-specific adapter the completed allocation without a
  slot-list copy.

Process dictionary key and value pairs are separated into stable category
ranges during their interleaved traversal. Inbox messages and sequence labels
retain the inbox's single aggregate O(1) count: messages fill from the front,
labels fill from the back, and one label-subrange reversal restores provider
order after the scan.

## Counter evidence

The existing `test-observability` stopped-scheduler snapshot now records:

- `category_seal_enumerations`;
- `category_seal_slots`;
- `retained_zero_categories`;
- `inbox_front_slots`; and
- `inbox_back_slots`.

The ordinary explicit-GC fixture proves one collection produces one seal
enumeration, the seal-slot total equals the presented root total, and the
closed version 1 matrix retains all eleven current zero categories. Snapshot
merge and take tests preserve exact additive totals. These counters are
load-tolerant and are suitable for checking structural work before any
quiet-host timing run.

## Focused evidence

The packet carries:

- deterministic and property coverage for interleaved dictionary and inbox
  providers, category order, exact ranges, and complete filling;
- fail-closed coverage for a missing typed zero authority;
- a moving-GC differential comparing the category-major seal with the former
  append-order enumeration over the same semantic holders;
- a compile-fail boundary proving external scheduler consumers cannot forge the
  private category seal; and
- allocation-reuse and incomplete-allocation tests at the legacy `Rootset`
  handoff.

## Remaining boundary

This packet does not convert a production holder to `ExecutionWord`, embed
`RegionSetOwner` in `ProcessHeap`, add dynamic native-statepoint roots, trace
reachable graph interiors, or grant collection completion, quiescence,
retirement, or reuse authority. A separate completed second 5a packet supplies
the exclusive owner-qualified word adapter without changing those limits.
Slice 5b owns atomic holder and heap conversion, and Slice 5c owns complete
trace and reuse convergence.
