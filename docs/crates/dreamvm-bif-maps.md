# dreamvm-bif-maps

Status: ready
Milestone: v0.4 (A4)
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

Native Rust implementations of the `maps:` module BIFs (plus the
`erts_internal:*` map iterator-protocol primitives that back them) needed for
OTP behaviours and Phoenix-readiness. Most BIF bodies are pure functional
BIFs written via `#[dreamvm_bif_macro::bif]` (ADR 0003) and need no process
context. The higher-order BIFs that take a `Fun` argument
(`update_with/{3,4}`, `merge_with/3`, `intersect_with/3`, and the
fun-comparator form of `iterator/2`) live in a separate `HO_BIF_REGISTRY` and
call the fun via `BifProcess::apply_fun`.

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
preserving the `Hash` impl. `Repr::Map` remains unchanged in `dreamvm-term`.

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

Iteration:
- `maps:keys/1` (cost = 2) -- list of keys in *any* order per the OTP spec.
  DREAM's `Repr::Map` Vec is sorted, so the keys come out in sorted BEAM term
  order -- a valid "any order" result, not a guaranteed contract. Raises
  `{badmap, M}`.
- `maps:values/1` (cost = 2) -- list of values in the same (key) order; raises
  `{badmap, M}`.
- `maps:iterator/1` (cost = 2) -- undefined-order iterator; returns `[0 | Map]`.
  Raises `{badmap, M}`.
- `maps:iterator/2` (cost = 3 atom-order / 5 fun-order) -- ordered iterator.
  `undefined` -> `[0 | Map]`; `ordered`/`reversed` -> `[Keys | Map]` (the
  ascending/descending key list); a 2-arity `Fun` comparator -> `[SortedKeys |
  Map]` (HO path). The iterator term is observable from Erlang, so the key
  list is materialised. Raises `badarg` (NOT `{badmap, M}`) on a non-map or an
  invalid `Order` -- every OTP `iterator/2` clause guards on `is_map(M)`.
- `maps:next/1` (cost = 2) -- advance an iterator one step; accepts `{K,V,I}`,
  `[Path | Map]`, or `none`. Raises `badarg` on any other shape or a malformed
  ordered path (missing key / improper tail).

Combination (cost = 3):
- `maps:merge/2` -- merge two maps; right (`Map2`) wins on duplicate keys;
  raises `{badmap, M}` for first non-map arg.

`maps:to_list/1` accepts a map *or* an iterator (OTP's `map() | iterator()`):
`to_list(none) -> []`, `to_list(Iter) -> [{K,V}, ...]`, and a non-map
non-iterator raises `{badmap, Iter}`.

### erts_internal iterator protocol

`erts_internal:map_next/3`, `erts_internal:mc_iterator/1`, and
`erts_internal:mc_refill/1` back `maps.beam`'s iterator/next/to_list bodies and
the OTP-26+ map-comprehension lowering. They are registered in `BIF_REGISTRY`
alongside the `maps:*` entries.

### Higher-order BIFs (`HO_BIF_REGISTRY`)

`update_with/{3,4}`, `merge_with/3`, `intersect_with/3`, and fun-comparator
`iterator/2`. Each validates `is_function(Fun, N)` up front (matching OTP's
head guards) before any map work, so an invalid callback is rejected even in
empty/disjoint/missing-key cases.

`update_with/{3,4}` apply the user fun via the trap+resume substrate
(`BifProcess::setup_closure_entry` -> `BifReturn::ApplyFunCall` ->
`resume_maps_update_with_{3,4}`), so the fun runs as a reduction-counted,
preemptible process step rather than a synchronous inline call. This holds for
BOTH anonymous closures AND external `fun M:F/A` references whose target is
user bytecode: `setup_closure_entry` resolves the external fun's module/export
and traps it the same way. A native-BIF external fun (e.g. `fun lists:member/2`)
still dispatches synchronously -- native BIFs are non-blocking. A stub process
(unit tests, no real interpreter) falls back to the synchronous `apply_fun`
path. The absent-key paths (`/3` badkey, `/4` Init-insert) make no fun call and
return synchronously. A long external-fun updater no longer monopolises the
scheduler slot (see `crates/dreamvm/tests/ho_bif_preempt.rs`).

`iterator/2` is dual-registered: the atom-Order forms
(`undefined`/`ordered`/`reversed`) are a pure BIF in `BIF_REGISTRY`, and the
fun-comparator form lives here in `HO_BIF_REGISTRY` (`maps_iterator_2_fun_ho`,
which sorts the keys by calling the comparator). The regular `BIF_REGISTRY`
lookup wins by position in interp's `CallExt`, so the interpreter must inspect
the second argument and route a `Repr::Fun` Order here -- otherwise the
fun-Order call hits the non-HO BIF (which has no process context to evaluate
the comparator) and wrongly raises `badarg`. See `is_maps_iterator_fun_order`
in `dreamvm-interp`.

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
- `put/3`, `update/3`, `remove/2`, `take/2`, `without/2`, `with/2`,
  `to_list/1`: `cost = 2`. `put/3`, `update/3`, `remove/2`, `take/2` are
  **persistent O(log n)** single-key ops (`map_put_persistent` /
  `map_update_persistent` / `map_remove_persistent` in `helpers.rs`): the small
  arm clones the bounded (<=32) sorted Vec + binary-search-inserts, the large
  arm does a persistent HAMT insert/remove on a structurally-shared clone,
  off-heaping only the freshly-inserted key/value (the same technique as the
  `put_map_assoc` opcode). This avoids the old `as_map().into_owned()`
  whole-map materialise+sort+rebuild that made a fold of N puts O(N^2) -- a
  50k-put fold dropped from ~240s to ~50ms. `without/2`/`with/2` materialise
  once (genuinely bulk; not called in a per-element fold). `to_list/1` does no
  sort (the Vec is already sorted).
- `from_list/1`, `from_keys/2`: `cost = 3` (O(n log n) sort).
- `keys/1`, `values/1`: `cost = 2` (O(n) cons cells). Perf: build the
  result cons chain directly off the sorted slice by reverse iteration,
  skipping the intermediate `Vec<Term>` the collect-then-`vec_to_list`
  shape paid (mirrors the lists wave-1 borrow-stream discipline). One
  Vec allocation per call eliminated; per-entry work is a clone + a cons.
- `iterator/1`: `cost = 2`. `iterator/2`: `cost = 3` (atom Order) / `cost = 5`
  (fun Order, HO path). `next/1`: `cost = 2`. The `ordered`/`reversed` arms
  build the observable `[Keys | Map]` key list the same streamed way as
  `keys/1` (no intermediate Vec).
- `merge/2`: `cost = 3` (O(n+m) sorted merge).
- HO BIFs: `update_with/{3,4}`: `cost = 3`; `merge_with/3`,
  `intersect_with/3`: `cost = 5`.
- `erts_internal:map_next/3`: `cost = 2`; `mc_iterator/1`, `mc_refill/1`:
  `cost = 1`. Perf: `build_iterator_chain` (3-tuple) and `build_list_prefix`
  (2-tuple) build each tuple via `Term::tuple3` / `Term::tuple2`, which
  write the inline `SmallVec<[Term; 4]>` store directly with no transient
  `Vec<Term>` malloc per tuple. This is the primitive `maps:fold/3` /
  `map/2` / `filter/2` / `filtermap/2` lower to via `maps.beam`'s
  user-module body, so the saving lands on every full-map iteration.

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
- **`maps:iterator/2` with fun-order routing** -- the fun-comparator form is
  implemented and OTP-faithful as a HO BIF (`maps_iterator_2_fun_ho` in
  `higher_order.rs`), but it is **not reachable** under the current interpreter
  dispatch: `dreamvm-interp` consults the regular `BifTable` before the
  `HoBifTable`, so `maps:iterator/2` always resolves to the non-fun pure BIF,
  which raises `badarg` on a `Fun` Order. Routing a fun `Order` to the HO table
  requires an interpreter change (a CROSS-CRATE fix in `dreamvm-interp`'s
  CallExt/CallExtOnly dispatch), not a maps-crate change. Tracked as a
  cross-crate item; the maps-side implementation is ready.
- **HAMT-path ordered iterator** -- `erts_internal:map_next` now handles list
  paths (for ordered/reversed iterators), but only in DREAM's sorted-Vec
  layout. If the HAMT transition ever lands (>32 keys), ordered-iterator
  correctness needs re-validation. v0.6-CONTINGENT (triggered by HAMT work).

## Definition of done

v0.3:
- [x] The pure construction/access/iteration/combination BIFs implemented;
      dispatch via `BifTable`; each reachable via `BIF_REGISTRY`.
- [x] Oracle-driven unit tests via the oracle test.
- [x] Differential oracle: `cargo xtask gen-maps-oracle` spot-checks pass against
      the `mise.toml`-pinned OTP (29.0.1); `tests/oracle.rs` asserts DREAM's BIF
      table matches every entry.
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
      pure BIFs; unit tests + oracle entries for error paths and shape checks.
- [x] `iterator/2 ordered` returns the OTP-observable `[Keys | Map]` key-list
      form (not `[0 | Map]`); non-map / invalid-order raise `badarg` (not
      `{badmap, M}`), matching OTP's `is_map(M)`-guarded clauses.
- [x] `to_list/1` accepts a map *or* an iterator (`map() | iterator()`).
- [x] `erts_internal:map_next/3` list-path raises `badarg` on a missing key or
      improper tail (OTP `ordered_badarg`), not a silent skip/truncate.
- [x] `merge_with/3`, `intersect_with/3` implemented as HO BIFs.
- [x] HO BIFs validate `is_function(Fun, N)` up front (OTP guard order):
      `update_with` -> badmap-then-badarg-then-badkey; `merge_with` /
      `intersect_with` -> badarg-before-badmap; fun `iterator/2` -> badarg.
- [ ] HO BIF differential oracle entries (require `.beam` fixtures with real
      funs + HoBifTable dispatch in the oracle driver). v0.6-IN.

## Test strategy

- **Differential oracle**: `tests/oracles/maps_oracle.toml` carries the curated
  input set verified against the pinned OTP 29.0.1 (provenance pin enforced by
  `tests/oracle.rs`). Coverage spans every pure `maps:*` BIF plus the iterator
  protocol: `iterator/1`, `iterator/2` (ordered key-list shape, empty-map
  `[[]|#{}]`, non-map `badarg`, invalid-order `badarg`), `next/1`, and
  `to_list/1` (direct map, ordered-iterator, `none`, non-map `{badmap, _}`).
  Exception rows that set `expected_reason` assert the exact reason term
  (badmap / badkey / badarg), so a wrong-reason regression is caught -- the
  class-only check is not sufficient.
- **Oracle gap (HO BIFs)**: `update_with/{3,4}`, `merge_with/3`,
  `intersect_with/3`, and fun-order `iterator/2` have no differential oracle
  entries; covered by unit tests with a `StubProcess`. HO oracle entries need
  `.beam` fixtures with real funs and HoBifTable dispatch in the oracle driver
  (v0.6-IN).
- **Oracle-driven unit tests** via `tests/oracle.rs`: map arguments constructed
  directly via `Term::map_from_pairs(...)`; no `.beam` fixture needed for the
  pure-BIF tests.
- Integration-level coverage of the iterator protocol comes through the
  gen_server / Phoenix `.beam` fixtures that drive `maps.beam`'s
  iterator/next/to_list bodies (e.g. `maps_fold_throw_probe`).
- **Tuple-key enumeration regression guard** (`map_enum_tuplekey`, in
  `dreamvm-interp`'s `interp_oracle.toml`): real `.beam` fixture proving map
  enumeration over a map whose KEYS are themselves 2-tuples (the
  `Phoenix.Tracker.State.replicas` shape, `#{ {Node, Vsn} => up | down }`)
  yields `{Key, Value}` association data -- never a bare key -- via every
  lowering: `maps:fold/3` (the path Elixir `for {K,V} <- Map` compiles to;
  `Elixir.Enum.reduce/3` -> `maps:fold(Fun, Acc, Map)` with `Fun(K, V, Acc)`),
  `maps:next/1`, `maps:to_list/1`, and the `K := V <- Map` generator. Added
  after a Phoenix presence load rig blamed `down_replicas/1` on a
  map-enumeration bug; differential `.beam` execution over both flatmap and
  HamtMap reps DISPROVED that -- DREAM matches OTP 29.0.1 exactly. The
  `down_replicas` defect is upstream State-struct corruption, not the maps
  lane (see the rerouted backlog entry).

## Runtime stance

Sans-io. Pure function calls; no I/O, no async, no `tokio`. Per ADR 0002.

## Dependencies

- `dreamvm-term` (workspace dep). `Term`, `Repr`.
- `dreamvm-error` (workspace dep). `Exception`, error class taxonomy.
- `dreamvm-bif-macro` (proc-macro, exempt from layer rule). `#[bif]` attribute.
- `dreamvm-bif-traits` (workspace dep, layer 5). `SchedulingPolicy`, `BifProcess`.
- `erly-symbols` (workspace dep). `Atom` (for interner-free exception constructors).
- `imbl` (workspace dep). `HamtMap` (persistent hash-trie) for the large-map
  representation helpers.
- `inventory` (workspace dep). BIF registration plumbing per ADR 0003.

Does not depend on `dreamvm-interp` or `dreamvm-bif-erlang`. Layer 6; the
dependency flows upward from the interpreter to this crate, not the other way.

## Open questions

- **Fun-order `iterator/2` routing** is a cross-crate item: the maps-side HO
  implementation is OTP-faithful, but `dreamvm-interp` resolves the regular
  `BifTable` before the `HoBifTable`, so a `Fun` `Order` never reaches it.
  Resolution lives in the interpreter's CallExt/CallExtOnly dispatch, not in
  this crate.
