# dreamvm-bif-lists

Status: ready
Milestone: v0.6 (native HO BIFs + OTP error-class / representative-order
  fidelity); post-v0.4 audit (reverse/1 function_clause, sum/1 badarith,
  == vs =:= oracle pinning)
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The load-bearing subset of OTP's `lists:*` module for DREAM, implemented on
the `#[bif]` macro from `dreamvm-bif-macro`.

v0.3 ships 38 pure BIFs covering construction (`reverse`, `append`, `concat`,
`flatten`, `last`, `nth`, `nthtail`, `prefix`, `suffix`, `subtract`, `delete`,
`droplast`, `duplicate`), search / lookup (`member`, `keyfind`, `keysearch`,
`keymember`, `keystore`, `keydelete`, `keyreplace`, `keytake`), sort / merge
(`sort/1`, `keysort`, `usort/1`, `merge/2`, `umerge/2`), sequence + reductions
(`seq/2`, `seq/3`, `min`, `max`, `sum`), and zip (`zip`, `unzip`, `zip3`,
`unzip3`). Each BIF is `#[bif]`-annotated; the macro generates the dispatch
table entries.

The crate ships seven native higher-order BIFs in `HO_BIF_REGISTRY` /
`HoBifTable`: `sort/2`, `usort/2`, `merge/3`, `umerge/3`, `filtermap/2`,
`zipwith/3`, `zipwith3/4`. These have no pure-Erlang fallback path, so the
crate owns them; each invokes the user-supplied `Fun` via
`process.apply_fun()`. The list-iteration HO functions (`map/2`, `filter/2`,
`foldl/3`, `foldr/3`, `foreach/2`, `any/2`, `all/2`, `takewhile/2`,
`dropwhile/2`, `partition/2`, `flatmap/2`) are NOT implemented here -- they
run via `lists.beam`'s user-module body through the regular `CallFun`
dispatch path.

The `==` vs `=:=` cleanup (post-mortem #3) is complete: all key/search BIFs
use `Term::cmp_equiv_eq` (BEAM `==` with numeric coercion) instead of Rust
`==` (which is `=:=`). Sort/merge BIFs (`sort/1`, `usort/1`, `merge/2`,
`umerge/2`, `keysort/2`) stable-sort under the BEAM `==` ordering so
numerically-equal `Int`/`Float` keep OTP's input-order representative.

## Scope

- All `lists:*` BIFs required for OTP gen_server, supervisor, and gen_statem to
  load and run correctly under DREAM at v0.3.
- `#[bif]`-annotated implementations; no hand-written dispatch table entries.
- BEAM-faithful error semantics: `badarg` on wrong arity or wrong type, matching C BEAM.
  Exceptions where OTP's pure-Erlang body raises a *clause-match* failure rather
  than `badarg` are mirrored exactly: `zip/2`, `zip3/3`, `unzip/1`, `unzip3/1`
  raise `function_clause` (NOT `badarg`) on unequal lengths, an improper tail, a
  non-list argument, or an element of the wrong tuple shape -- matching the
  recursive clauses in OTP `lib/stdlib/src/lists.erl:786-800` (zip), `871-873`
  (zip3), `825-826` (unzip). Pinned by the `zip_2_unequal_*`, `zip3_3_*`,
  `unzip_1_*`, `unzip3_1_*` exception entries in the differential oracle.
- Differential oracle entries for each BIF (ADR 0008).

## Out of scope

### Out of domain

- **List comprehension syntax.** Desugared by the Erlang compiler to BIF calls
  before reaching DREAM; not a BIF concern.
- **Binary match syntax.** `binary` module, not `lists`.

### Deferred (with engineering reason)

- **Full `lists` module surface beyond the OTP-behaviour requirement.** v0.3
  ships the load-bearing subset; remaining `lists` BIFs land when they are
  exercised.
- **DREAM-executed higher-order oracle entries** -- the seven native HO BIFs
  (`sort/2`, `usort/2`, `merge/3`, `umerge/3`, `filtermap/2`, `zipwith/3`,
  `zipwith3/4`) ship with `StubProcess` unit tests in `higher_order.rs`
  (happy paths plus the OTP error classes: `case_clause` on bad ordering /
  filtermap returns, `function_clause` on non-list args). The committed
  `lists_oracle.toml` carries `ho_only = true` rows documenting OTP-verified
  expected values, but the in-crate oracle driver dispatches only through
  `BifTable` and skips them, because driving an HO BIF end-to-end needs a
  real `P: BifProcess` whose `apply_fun` runs loaded `.beam` bytecode -- a
  layer-7 (`dreamvm-interp`) capability that a layer-6 dev-dep cannot pull in
  without a cycle. A lists-owned differential oracle that drives each HO BIF
  through a real closure is the residual v0.6-IN item; the `gen-lists-oracle`
  xtask spot-checks the HO expected values against pinned OTP in the interim.
- **Full multi-removal `lists:subtract/2` streaming path** -- empty RHS and
  singleton RHS now avoid left-list materialisation, but multi-removal keeps
  the materialised fallback. A naive borrowed drop-plan regressed sparse
  multi-removal; the remaining win needs an OTP-shaped threshold or multiset
  path like `erts/emulator/beam/erl_bif_lists.c` `subtract_2`.

## Definition of done

- [x] Load-bearing `lists:*` BIFs implemented (38 entries in BIF_REGISTRY
      across construction, search/lookup, sort/merge, sequence, key ops, zip).
- [x] `#[bif]`-annotated; no hand-written dispatch boilerplate.
- [x] BEAM-faithful error semantics on type errors: `badarg` for the BIF-class
      functions, `function_clause` for the single-head-clause pure-Erlang
      accessors (`last/1`, `nth/2`, `droplast/1`, `min/1`, `max/1`).
- [x] Per-BIF oracle entries committed (`tests/oracles/lists_oracle.toml`;
      verified against OTP 29.0.1, including exception class+reason and
      cross-type numeric coverage). HO entries are `ho_only` placeholders
      (see Test strategy).
- [x] All workspace gates green (fmt, clippy, build, test, check-layers).
- [x] No regressions in existing test suite.
- [x] Release-readiness walk at Z3 confirms the 7-item ADR 0005 checklist (clean).
- [x] `==` vs `=:=` per OTP: key/search BIFs (`keyfind`, `keysearch`,
      `keymember`) use `cmp_equiv_eq` (BEAM `==`, `CMP_EQ`); `member/2` uses
      `=:=` (OTP `eq()` -- no int/float coercion); `usort`/`umerge` dedup under
      `==`; `subtract/2` matches under `=:=`. Sort/merge keep OTP's stable
      input-order representative for `==`-equal `Int`/`Float`.
- [x] Interpreter dispatch wired: interp checks HO BIF tables as a third
      fallback in `CallExt` / `CallExtOnly`.
- [x] Native HO BIFs `sort/2`, `usort/2`, `merge/3`, `umerge/3`,
      `filtermap/2`, `zipwith/3`, `zipwith3/4` implemented in
      `HO_BIF_REGISTRY` / `HoBifTable` with OTP-faithful error classes
      (`case_clause` on bad fun returns, `function_clause` on non-list args);
      `StubProcess` unit tests in `higher_order.rs` cover them.
- [ ] DREAM-executed HO BIF oracle entries (v0.6-IN; requires `HoBifTable`
      dispatch through a real closure in the oracle test driver -- a layer-7
      capability, see Test strategy).

## Performance budget

- **Per-BIF call overhead**: O(1) dispatch via `#[bif]` table; matches
  `dreamvm-bif-erlang` baseline.
- **Sorting (`lists:sort/1-2`)**: O(n log n) via Rust's stable `sort_by` (OTP
  sort is stable); measure at criterion harness against C BEAM on a
  10k-element list.
- **Hot search and mutation BIFs**: `lists_search` criterion coverage measures
  `member/2`, `delete/2`, the keyfind/keymutation family, and representative
  `subtract/2` shapes across sizes 10/100/1000.
- **Borrowed no-op paths**: `delete/2`, `keydelete/3`, `keyreplace/4`, and the
  empty/singleton fast paths in `subtract/2` return the original list on a
  validated no-op instead of rebuilding a value-equal copy.
- **Benchmarks**: criterion harness; baselines established as part of the
  B-chunk implementation and extended by the lists hot-BIF perf follow-ons.

## Test strategy

- **Differential oracle**: `tests/oracles/lists_oracle.toml` is a generated
  set authored from OTP 29.0.1. The committed file is the spine of
  `tests/oracle.rs`, which dispatches each non-HO entry through `BifTable` and
  asserts DREAM matches the OTP-verified value (including exception class +
  reason). `cargo xtask gen-lists-oracle` is a full regenerator: it drives
  `apply(lists,'F',[Args])` per entry, authors every non-HO `expected_value`
  from OTP's output (via the shared `dream_oracle_fmt:fmt/1`), and cross-checks
  each exception class + reason. The aggregate `gen-all-oracles` sweep runs it
  in verify-only mode (regenerate-in-memory + byte-compare, never write).
  Coverage: 38 non-HO BIFs, each with at least one happy-path entry plus
  error-path entries for the common cases. Cross-type numeric `==`/`=:=` --
  including the int/float representative-order behaviour of sort/merge -- is
  additionally pinned by the `cross_type_numeric` integration test.
- **HO oracle rows (`ho_only`)**: the higher-order rows in the oracle document
  OTP-verified expected values but are skipped by `tests/oracle.rs` (it
  dispatches only through `BifTable`). Driving an HO BIF end-to-end needs a
  real `P: BifProcess` whose `apply_fun` runs loaded bytecode -- a layer-7
  capability a layer-6 dev-dep cannot pull in without a cycle. The seven
  native HO BIFs are covered by `StubProcess` unit tests in `higher_order.rs`
  (happy paths + OTP error classes); a DREAM-executed HO oracle is the v0.6-IN
  residual. The `ho_only` rows are the `curated` carve-out in the
  `gen-lists-oracle` full regenerator: their `fun` argument is not stored in
  the TOML, so the generic `apply(lists,'F',[Args])` drive cannot reconstruct
  the call. They are read through verbatim until the interp-driven HO harness
  lands.
- **Oracle regeneration**: the oracle file is generated -- `gen-lists-oracle`
  drives the pinned OTP over the whole input set and authors every non-HO value
  from OTP's actual output (ADR 0008 amendment). After an OTP bump, re-run
  `cargo xtask gen-lists-oracle` and bump `[provenance].generated_at`
  deliberately. Captures are keyed positionally (the oracle has a few duplicate
  `name`s with different args), not by name. See ADR 0008.
- **Constructed-input tests**: type-error paths (`badarg`) for each BIF.
- **Real fixtures**: integration via `ring.beam` and OTP-behaviour `.beam` files
  (these exercise `lists` indirectly).

## Runtime stance

Sans-io. Pure functional over `Term` values. No async, no I/O, no tokio.
Layer-6 crate per ADR 0002.

## Dependencies (v0.3)

- `dreamvm-term` (path dep) -- `Term` is the argument and return currency.
- `dreamvm-bif-traits` (path dep) -- indirect; the `#[bif]` proc-macro generates
  code that references `dreamvm_bif_traits` symbols at expansion time. Not
  imported directly in `src/` but must remain in Cargo.toml.
- `dreamvm-bif-macro` (proc-macro, compile-time only) -- `#[bif]` attribute.

## Error-semantics fidelity notes

### Native HO BIF error classes

The seven native HO BIFs guard the fun argument with `is_function(Fun, Arity)`
and raise `error:function_clause` when it is not a fun of the right arity (or
when the list argument is not a proper list -- the OTP wrappers pattern-match
the list spine). `sort/2`, `usort/2`, `merge/3`, `umerge/3` raise
`error:{case_clause, V}` when the ordering fun returns a non-boolean, and
`filtermap/2` raises `error:{case_clause, V}` when the callback returns
anything other than `false`, `true`, or `{true, Val}` -- matching OTP's
`case Fun(...) of ... end` scrutiny. Verified against live OTP 29.0.1.

### `lists:reverse/1` error class

`reverse/1` on a non-list argument raises `error:function_clause` (was
`error:badarg`). Verified against live OTP 29.0.1.

### `lists:sum/1` element error

`sum/1` with a non-number element raises `error:badarith` (was `error:badarg`).
Verified against live OTP 29.0.1.

### `lists:concat/1` float element

`concat/1` stringifies float elements via `float_to_list/1`
(`[{scientific, 20}]`, C `%.20e`), matching OTP's `thing_to_list/1`
(`lib/stdlib/src/lists.erl:1285`). Verified against live OTP 29.0.1.

## Open questions

- Which exact BIF subset does gen_server require? Enumerate at B-chunk start
  from OTP source (`lib/stdlib/src/gen_server.erl`).
- `lists:delete/2` invalid-input parity: OTP 29.0.1 `lists.erl` raises
  `function_clause` for a non-list argument or an improper tail reached by the
  recursive clauses. The current native implementation raises `badarg` through
  proper-list validation. The `perf/lists-delete-subtract` lane preserved the
  existing error class by assignment; route a parity cleanup separately before
  changing tests.
