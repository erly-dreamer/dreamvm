# Detached graph observation

## Purpose

This note defines the load-tolerant structural evidence available for DREAM's
current detached message and storage representation. It also prevents that
representation from being mistaken for the fragment lifecycle selected as an
RA-2 design target.

The current implementation copies heap-backed values through
`Term::copy_into(Arena::off_heap())`. `OffHeapTerm` certifies that the resulting
per-cell graph is independent of process storage. Direct off-heap mailbox
copies use the same destination without wrapping the result. There is no
contiguous fragment allocation, fragment header, root offset, external
manifest, or encoded lifecycle state.

## Exact counters

Enable `dreamvm-term/test-observability`, reset the caller thread immediately
before fixed logical work, and take its snapshot after that thread stops
mutating observed storage. Merge only stopped caller-thread snapshots.

`TermStorageObservationSnapshot` reports:

- `detached_graph_builds`, one for each heap-backed graph-copy root whose
  requested destination is `Arena::off_heap()`;
- `detached_graph_copied_words`, one for each tagged cons, boxed, or immediate
  occurrence visited by those iterative copies;
- `detached_refc_binary_retain_actions`, one for each copied binary or
  bitstring leaf that physically retains refcounted backing; and
- `detached_refc_binary_slack_bytes`, the saturating sum of retained backing
  bytes beyond logical value bytes for those retain actions.

The slack figure is occurrence-weighted. If distinct copied occurrences share
one root, each physical retain contributes its own slack. It is suitable for
comparing fixed-work ownership policies, but it is not unique resident memory.
Allocator headers, map interiors, closure metadata, and resource allocation
sizes remain outside this counter family because the current boundary cannot
observe them exactly. Mutable match contexts also retain binary backing, but
their current shape does not retain the original logical window needed for an
exact slack figure, so this family omits them rather than inferring one.

`detached_graph_builds` overlaps the existing off-heap graph-copy request
bucket. `OffHeapTerm::detach` also records its immediate or heap-backed root.
These views classify the same work and must not be added together.

## Lifecycle boundary

The observer does not report attach, integrate, or retire transitions. Moving
an `OffHeapTerm` into a raw inbox `Term` transfers Rust ownership but does not
change an encoded storage state. An on-heap receiver copies a staged graph and
then drops ordinary per-cell owners. An off-heap receiver currently copies
again into another detached graph. Neither path has a fragment authority that
could emit a truthful lifecycle transition.

Likewise, refcounted leaves retain ownership directly through their Rust
fields. There is no manifest entry whose retirement can be paired with one
exact release. Counting final `Arc` drops would answer a different question,
and emitting zero transitions would confuse missing representation with zero
work.

RA-2 must introduce the explicit fragment owner and external manifest before
adding those counters. The future owner should record transitions only at its
state-changing methods and pair every sealed manifest entry with transfer or
release at retirement. Existing detached build, copied-word, retain-action,
and slack counters then provide the before-state for fragment layout
tournaments without prejudging the layout.

## Focused verification

The observer tests exercise direct process-local and off-heap copies in the
same reset window, a retained binary subrange with known slack, and an
immediate detach that performs no graph build. Run both representation shapes:

```console
cargo test -p dreamvm-term --features test-observability \
  storage_observation --lib
cargo test -p dreamvm-term --features unsafe-arena,test-observability \
  storage_observation --lib
```

The feature-off crate test proves ordinary builds do not compile observer
storage or recording calls:

```console
cargo test -p dreamvm-term --lib
```
