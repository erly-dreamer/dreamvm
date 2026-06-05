# dreamvm-bif-maps

Status: ready
Milestone: v0.4 (A4)
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

Native Rust implementations of the `maps:` module BIFs needed for OTP
behaviours and Phoenix-readiness. All BIF bodies are written via
`#[dreamvm_bif_macro::bif]` (ADR 0003). Pure functional BIFs; no process
context required.

## Map representation decision

DREAM's `Repr::Map` carries `Vec<(Term, Term)>` (the v0.1 placeholder shape
in `dreamvm-term`). This crate maintains the **sorted-key invariant**: all
map values in `Repr::Map` are kept sorted by BEAM term order (`Term::cmp`),
matching C BEAM's flatmap layout (sorted `{key, val}` array for maps with
<= `MAP_SMALL_MAP_LIMIT` = 32 entries). BTreeMap is used as an intermediate
for sorted-merge operations in `maps:merge/2`, with the result converted back
to a sorted Vec.

### Why sorted Vec rather than BTreeMap in the Repr?

`BTreeMap<Term, Term>` does not implement `std::hash::Hash` in Rust's stdlib
(ordered maps don't hash consistently). Changing `Repr::Map` from
`Vec<(Term, Term)>` to `BTreeMap<Term, Term>` would break `Term`'s `Hash`
impl, which must remain consistent with `Eq` per the Rust contract. The sorted
Vec delivers identical O(log n) lookup performance via binary search while
preserving the `Hash` impl. This is documented as a v0.3 decision;
`Repr::Map` remains unchanged in `dreamvm-term`.

### HAMT transition

C BEAM transitions from flatmap to HAMT (hashmap) at `MAP_SMALL_MAP_LIMIT` = 32
entries. DREAM v0.3 uses the sorted Vec for all maps regardless of size.
Maps larger than 32 entries will work correctly but will not match C BEAM's
HAMT internal layout, which only matters for iteration order observability
(HAMT iteration order is undefined in the BEAM spec; `maps:next/1` observability
is a v0.4 deferral). OTP gen_server and Phoenix-facing state maps are typically
well under 32 keys.

## Scope

### BIF list (v0.3)

Construction + sizing (cost = 1-3):
- `maps:new/0` -- returns empty map; never raises.
- `maps:from_list/1` -- build from `[{K, V}]`; raises `badarg` on non-list
  or non-2-tuple elements; last write wins for duplicate keys.
- `maps:to_list/1` -- convert to `[{K, V}]` in sorted key order; raises
  `{badmap, M}` if not a map.
- `maps:from_keys/2` -- build from key list with uniform value; raises `badarg`
  on non-list.
- `maps:size/1` -- returns count; raises `{badmap, M}` if not a map.
- `maps:is_key/2` -- returns `true`/`false`; raises `{badmap, M}` if not a map.

Access + update (cost = 1-2):
- `maps:get/2` -- raises `{badkey, K}` if absent; raises `{badmap, M}` if
  second arg is not a map. This is the deliberate non-badarg exception shape.
- `maps:get/3` -- default-value variant; never raises `{badkey, _}`.
- `maps:find/2` -- returns `{ok, V}` or the atom `error`; raises `{badmap, M}`.
- `maps:put/3` -- upsert; raises `{badmap, M}`.
- `maps:update/3` -- replace existing key only; raises `{badkey, K}` if absent;
  raises `{badmap, M}`.
- `maps:remove/2` -- idempotent; raises `{badmap, M}`.
- `maps:take/2` -- returns `{V, Map2}` or the atom `error`; raises `{badmap, M}`.
- `maps:without/2` -- remove keys in list; raises `badarg` on non-list map,
  raises `{badmap, M}` on non-map second arg.
- `maps:with/2` -- keep only listed keys; raises `badarg` on non-list map,
  raises `{badmap, M}` on non-map second arg.

Iteration (cost = 2):
- `maps:keys/1` -- list of keys in sorted term order; raises `{badmap, M}`.
- `maps:values/1` -- list of values in key-sorted order; raises `{badmap, M}`.

Combination (cost = 3):
- `maps:merge/2` -- merge two maps; right (`Map2`) wins on duplicate keys;
  raises `{badmap, M}` for first non-map arg.

Total: **18 BIFs**.

### Dispatcher

The registry entry point:

```rust
pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};
```

`BifTable::new()` mirrors the API in `dreamvm-bif-erlang`. The top-level VM
wires both registries at startup. The `BifRef` index is stable within a VM
instance but re-resolved on restart (same contract as `dreamvm-bif-erlang`).

### Reduction-cost accounting

Cost values per `#[bif(cost = N)]`:
- `new/0`, `size/1`, `is_key/2`: `cost = 1` (O(1) operations).
- `get/2`, `get/3`, `find/2`: `cost = 1` (binary search O(log n)).
- `put/3`, `update/3`, `remove/2`, `take/2`, `without/2`, `with/2`:
  `cost = 2` (O(log n) with allocation).
- `from_list/1`, `to_list/1`, `from_keys/2`: `cost = 3` (O(n log n) sort).
- `keys/1`, `values/1`: `cost = 2` (O(n) allocation).
- `merge/2`: `cost = 3` (O(n+m) sorted merge).

### Exception integration

- `{badmap, M}` for non-map arguments (equivalent to OTP's `EXC_BADMAP`,
  index 18 in `error_atom` array, `beam_common.c:401`).
- `{badkey, K}` for absent keys in `get/2`, `update/3` (OTP `EXC_BADKEY`,
  index 19, `beam_common.c:402`).
- `badarg` for non-list arguments to `from_list/1`, `from_keys/2`, `without/2`,
  `with/2`.

All exception constructors are interner-free (use `OnceLock`-cached atoms),
matching the pattern established in `dreamvm-bif-erlang`.

## Out of scope

### Out of domain

- **`maps:groups_from_list/2` and `/3`**. Pure-Erlang in OTP; internally calls
  `fold/3`. These can run via the interpreter (no layer-6 work needed).
- **`maps:intersect/2`**. Pure Erlang in OTP via `fold/3`. Same as above.

### Deferred (with engineering reason)

- **HO BIF oracle entries** -- `update_with/{3,4}`, `merge_with/3`,
  `intersect_with/3` ship with unit tests via `StubProcess`; differential
  oracle entries require `.beam` fixtures with real funs. v0.6-IN (BEAM
  parity; oracle test driver needs HoBifTable dispatch support).
- **`maps:iterator/2` with fun-order** -- the pure-BIF `iterator/2` handles
  `undefined`, `ordered`, `reversed`. The fun-comparator form is implemented
  as a HO BIF (`maps_iterator_2_fun_ho` in `higher_order.rs`) but is NOT
  routed by the pure-BIF path; the interpreter must check if Order is a fun
  and dispatch via HoBifTable. This routing is v0.6-IN (same apply_fun trap
  sweep that affects merge_with/update_with).
- **HAMT-path ordered iterator** -- `erts_internal:map_next` now handles list
  paths (for ordered/reversed iterators), but only in DREAM's sorted-Vec
  layout. If the HAMT transition ever lands (>32 keys), ordered-iterator
  correctness needs re-validation. v0.6-CONTINGENT (triggered by HAMT work).

## Definition of done

v0.3:
- [x] All 18 BIFs implemented; dispatch via `BifTable`; each reachable via `BIF_REGISTRY`.
- [x] Unit tests for all 18 BIFs via the oracle test (38 oracle entries).
- [x] Differential oracle: `cargo xtask gen-maps-oracle` spot-checks pass against
      OTP 28.3; `tests/oracle.rs` asserts DREAM's BIF table matches every entry.
- [x] Scope doc at `Status: ready`.
- [x] All gates green.

v0.4 A4:
- [x] `update_with/{3,4}` implemented in `HO_BIF_REGISTRY` / `HoBifTable`;
      `map/2`, `filter/2`, `fold/3`, `foreach/2`, `filtermap/2` dropped
      (run via maps.beam's user-module body + erts_internal:map_next/3).
- [x] All HO unit tests pass.
- [x] Interpreter dispatch wired (interp checks HO BIF tables as third fallback).
- [x] All workspace gates green (fmt, clippy, build, test, check-layers).

v0.6:
- [x] `iterator/1`, `iterator/2` (non-fun order), `next/1` implemented as
      pure BIFs; 11 unit tests pass; oracle entries for error paths and shape
      checks added (9 new oracle entries in `maps_oracle.toml`).
- [x] `merge_with/3`, `intersect_with/3` implemented as HO BIFs; 6 unit tests
      pass.
- [x] `erts_internal:map_next/3` extended to handle list-path form (for
      ordered/reversed iterators).
- [ ] HO BIF oracle entries (v0.6-IN; oracle test driver needs HoBifTable
      dispatch support).

## Test strategy

- **Differential oracle**: 34 + 9 = 43 entries in `tests/oracles/maps_oracle.toml`
  against OTP 28.3. The 9 new entries cover `iterator/1` (badmap, is_cons
  shape), `iterator/2` (ordered, badmap, badarg), and `next/1` (none returns
  none; first-key extraction; full-traversal count). Coverage: all 21 pure BIFs
  (18 original + iterator/1,2 + next/1) have at least one entry.
- **Oracle gap (HO BIFs)**: `update_with/{3,4}`, `merge_with/3`,
  `intersect_with/3` have no oracle entries; covered by unit tests. HO oracle
  entries need HoBifTable dispatch support in the oracle test driver (v0.6-IN).
- **Oracle-driven unit tests** via `tests/oracle.rs`: map arguments constructed
  directly as `Term(Repr::Map(...))`; no `.beam` fixture needed for pure-BIF
  tests.
- No `.beam` integration fixture: maps BIFs are consumed by gen_server/Phoenix.
  gen_server and Phoenix, not by the factorial path. Integration-level tests
  land with the gen_server fixture at v0.4.

## Runtime stance

Sans-io. Pure function calls; no I/O, no async, no `tokio`. Per ADR 0002.

## Dependencies

- `dreamvm-term` (workspace dep). `Term`, `Repr`.
- `dreamvm-error` (workspace dep). `Exception`, error class taxonomy.
- `dreamvm-bif-macro` (proc-macro, exempt from layer rule). `#[bif]` attribute.
- `dreamvm-bif-traits` (workspace dep, layer 5). `SchedulingPolicy`, `BifProcess`.
- `erly-symbols` (workspace dep). `Atom` (for interner-free exception constructors).

Does not depend on `dreamvm-interp` or `dreamvm-bif-erlang`. Layer 6; the
dependency flows upward from the interpreter to this crate, not the other way.

## Open questions

None at v0.3 ship.
