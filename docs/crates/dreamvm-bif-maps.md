# dreamvm-bif-maps

Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## Purpose

`dreamvm-bif-maps` implements the native `maps:*` operations and the
`erts_internal:*` iterator primitives consumed by `maps.beam`. It owns the
pure dispatch table, the higher-order dispatch table, and resumable callback
state for native map operations.

The crate is sans-I/O. It transforms `Term` values and describes continuation
work; it does not own a scheduler, loader, or async runtime.

## Map representation

DREAM follows OTP's broad representation split:

- maps with at most 32 entries use `SortedMap`, a compact key-sorted vector;
- larger maps use a persistent `dreamvm_term::HamtStore` HAMT whose contents
  are detached from process arenas.

Point lookups and mutations dispatch directly to the active representation.
Small-map operations use binary search over the bounded sorted slice. Large-map
operations use persistent HAMT lookup, insertion, and removal so unchanged
nodes can be shared safely.

Bulk operations materialize sorted pairs only when their observable result
needs key order. `merge/2` avoids that path for large inputs by applying one
map's entries to a structurally shared HAMT, with the right map winning on
duplicate keys.

## Enumeration order

BEAM leaves a map's enumeration order unspecified and requires only that every
undefined-order surface agrees. DREAM enumerates a small map in its stored
ascending order and a large map in its HAMT representation order, which is
hash-distributed rather than sorted.

There is one authority for that sequence,
`Term::hamt_enumeration_order`. `helpers::enumeration_pairs` serves `keys/1`,
`values/1`, and `to_list/1` from it, and the `erts_internal:map_next/3`
snapshot is built from it, so the iterator, `maps:fold/3`, and map
comprehensions cannot drift from the three list-returning BIFs. Anything that
needs ascending term order asks for it explicitly through `helpers::as_map`:
`iterator/2`'s `ordered` and `reversed` forms, `with/2`, `without/2`, and the
mutation helpers that rebuild through the sorted-Vec constructor.

A hash-distributed order is a correctness requirement, not a preference. A
total order places a key in the same relative position at every size, so an
upstream loop that grows a map until a probe key has neighbours on both sides
never terminates; `ets_SUITE:make_lm_with_dollar/3` is that loop.
`crates/dreamvm-term/tests/large_map_iteration_distribution.rs` is the bounded
ratchet for it.

Undefined-order large-map iteration lazily builds one immutable snapshot of
the HAMT's representation order. Construction runs in bounded continuation
slices. Matching OTP's allocation guard, the initial `map_next/3` call exposes
at most 32 associations; continued integer paths use the remaining reduction
slice, up to 968 associations at four reductions each. Unchanged clones share
the snapshot; any persistent insertion, update, or removal creates a fresh map
storage object with an empty cache. The snapshot retains one additional cloned
key/value handle per entry after the first traversal. Those handles are
recursively detached by the HAMT construction invariant, remain stable across
process collection, and do not participate in map equality, ordering, or
hashing.

## Responsibilities

The default `BIF_REGISTRY` contains the pure native operations:

- construction and sizing: `new/0`, `from_list/1`, `from_keys/2`, `size/1`,
  and `is_key/2`;
- access and update: `get/{2,3}`, `find/2`, `put/3`, `update/3`, `remove/2`,
  `take/2`, `without/2`, and `with/2`;
- iteration: `keys/1`, `values/1`, `iterator/{1,2}`, `next/1`, and
  `to_list/1`;
- combination: `merge/2`;
- iterator support: `erts_internal:map_next/3`, `mc_iterator/1`, and
  `mc_refill/1`.

Functions such as `map/2`, `filter/2`, `fold/3`, `foreach/2`, and
`filtermap/2` remain ordinary functions in `maps.beam`. They iterate through
the `erts_internal` protocol rather than a duplicate native implementation.

`HO_BIF_REGISTRY` contains operations that invoke a callback:

- `update_with/{3,4}`;
- `merge_with/3` and `intersect_with/3`;
- `iterator/2` when the order argument is a comparator fun.

These operations enter a closure through `BifProcess::setup_closure_entry` and
return a resumable continuation. A BEAM callback can therefore yield, raise, or
park on a receive without forcing the whole map operation to run synchronously.
External funs that resolve to bytecode use the same path; native BIF funs can
complete inline.

Under `term-heap-kernel-migration`, the owning `BifFn` table and its generated
`[Term]` shims are absent. Stateless registration comes only from the lexical
`dreamvm-bif-traits` inventory. The higher-order table remains available
because it is a distinct process-authority pole, not a stateless compatibility
adapter. `keys/1` and `values/1` use lexical `NativeCall`/`BifArgs` bodies to
classify the live map and start the selected snapshot continuation. The
continuation retains the exact map root and builds the result in bounded
slices. A scalar overlay-key prefix can publish up to 64 associations per
owner admission; the continuation charges four reductions per committed
association and leaves the first non-scalar entry for the ordinary step.
Point mutation needs a selected BIF admission into the resident map
transaction; an owning `Term` body is not a fallback. The selected `remove/2`
row and the selected `put/3` and `update/3` rows are invariant-only
registrations that the interpreter preempts with the resident point
transactions. These registrations also make each MFA resolvable before module
autoload. `put/3` inserts or replaces, `update/3` replaces only an existing
key, and `remove/2` returns the original map for a missing key.
Selected `get/2` likewise registers the resident point-query path. Its lexical
body handles only a non-map argument, raising `{badmap, Map}` with the exact
second argument; a map reaching that body is an invariant failure. The point
query returns the resident value or raises `{badkey, Key}` for a missing key.
Converting the other pure bodies remains separate body work.

The interpreter inspects `maps:iterator/2` before ordinary table dispatch. An
atom order goes to the pure table; a fun order goes to the higher-order table.

## Semantics

Behavior must match the `maps` module from the OTP version pinned in
`mise.toml`. Important distinctions include:

- non-map arguments generally raise `{badmap, Map}`;
- a missing key raises `{badkey, Key}` for `get/2` and `update/3`;
- list-taking construction and selection functions retain their OTP `badarg`
  cases;
- `iterator/2` raises `badarg` for a non-map or invalid order because every
  OTP clause guards on `is_map(Map)`;
- higher-order functions validate callback arity in the same order as OTP's
  head guards, including empty, disjoint, and absent-key paths;
- `to_list/1` accepts a map, `none`, or a valid iterator;
- an ordered iterator exposes `[Keys | Map]`, while undefined order exposes
  `[0 | Map]`. These terms are observable from BEAM code and are not an
  internal encoding detail.
- unfinished iterator batches end in `[Path | Map]`; unfinished list-mode
  batches use `[Path, Map | Acc]`. Small maps finish in one bounded batch.
  Large-map paths are non-negative integer snapshot offsets. They must be
  treated as opaque and round-tripped to `map_next/3`; their numeric values do
  not reproduce ERTS' private trie-nibble encoding.
- undefined order is genuinely unspecified for HAMTs, and is DREAM's trie
  order, not OTP's. Callers needing stable BEAM term order use
  `iterator(Map, ordered)`.
- `mc_refill/1` has one OTP clause, `mc_refill([Path | Map])`. Any cons matches
  it, so a non-map tail is decided by `map_next/3` and raises `badarg`; a
  non-cons argument matches no clause and raises `function_clause`.
- `mc_iterator/1` validates a "used" iterator the whole way down. A `{K, V,
  Iter}` triple is returned unchanged only when the chain it heads terminates in
  `none` or in a `[Path | Map]` continuation `map_next/3` accepts; otherwise the
  result is `[]`. Arity alone is not the test.

Do not infer an exception reason or guard order from a neighboring function.
Check the pinned `maps.erl` or `erl_map.c` implementation and add a
differential for the edge being changed.

## Public integration surface

The default composition exports `BifTable`; both compositions export
`HoBifTable`, its registry metadata, and the start/resume functions used by
interpreter continuation dispatch. Application code should call `maps` through
BEAM code; these exports are runtime integration seams rather than a Rust
application SDK.

`dreamvm-interp` depends on this crate and performs scheduler-side callback
dispatch. This crate must not depend back on the interpreter.

## Verification

The verification layers answer different questions:

- `tests/oracles/maps_oracle.toml` and `tests/oracle.rs` compare pure BIF values,
  iterator shapes, and exact exception reasons with generated pinned-OTP data.
- crate unit and integration tests cover both `SortedMap` and `HamtMap`,
  persistent point updates, malformed iterators, and callback guard order;
- `dreamvm/tests/ho_bif_oracle.rs` drives higher-order operations through real
  loaded closures;
- `dreamvm/tests/ho_bif_preempt.rs` proves callbacks can park, resume, raise,
  and interleave with sibling processes;
- the 1,200-entry `map_large_iteration` real-BEAM fixture differentially
  covers complete undefined-order traversal, exact ordered traversal,
  list-mode continuation shape, and immutable-map iterator state through the
  HAMT representation; `map_enum_tuplekey` covers tuple keys through the
  `maps.beam` paths.

Run the crate tests for local work and the relevant full-VM test when callback
or iterator behavior changes. Follow the
[working loop](../process/loop.md) for branch-checkpoint and integrated-candidate
validation.

## Performance

Point reads and large-map mutations must stay on representation-specific paths;
collapsing a HAMT into sorted pairs turns repeated updates into quadratic work.
Ordered enumeration may sort a HAMT because key order is part of the requested
result; undefined-order enumeration must not, and no longer does.

`find/2` and `take/2` return the process-wide immediate cached `ok` and `error`
atoms. Their point-lookup paths perform no atom-registry lookup and acquire no
shared atom-cache mutex.

`keys/1`, `values/1`, and iterator construction build cons chains directly
from the enumeration pairs without an intermediate key/value vector. Iterator protocol
tuples use the fixed-arity term constructors. Trapping OTP operations charge
work in proportion to the entries they visit; higher-order operations retain
explicit continuation progress between callback invocations.

The lazy HAMT snapshot replaces the former eager sort plus complete nested
tuple chain, and no longer sorts at all. Its retained O(N) chunked handle storage is a deliberate
time/memory tradeoff: the first traversal builds and publishes it in bounded
slices, subsequent traversals avoid recollection and sorting, and each visible
batch allocates only its own tuples or list cells. The `maps_iter` Criterion
benchmark includes cold-snapshot, reused-snapshot, and eliminated
eager-reference full traversals.

Keep performance claims tied to the existing map benchmarks and full-VM churn
tests. Representation changes need coverage on both sides of the 32-entry
boundary.

## Dependencies

- `dreamvm-term` supplies map representations, terms, and ordering;
- `dreamvm-error` supplies exceptions and continuation outcomes;
- `dreamvm-bif-traits` supplies `BifProcess`;
- `dreamvm-bif-macro` generates pure BIF shims and metadata;
- `dreamvm-bif-lists` supplies the resumable comparator sort engine that
  fun-ordered `iterator/2` reuses;
- `imbl` supplies the persistent HAMT;
- `erly-symbols` supplies canonical atom identity;
- `inventory` collects BIF registrations.

Adding an interpreter, scheduler, I/O, or async-runtime dependency would
violate the crate boundary.
