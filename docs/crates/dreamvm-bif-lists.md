# dreamvm-bif-lists

Status: ready
Milestone: v0.4 (A4); post-v0.4 audit (HO BIF front-guards, reverse/1
  function_clause, sum/1 badarith, == vs =:= oracle pinning)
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

v0.4 A4 adds 11 higher-order BIFs (`map/2`, `filter/2`, `foldl/3`, `foldr/3`,
`foreach/2`, `any/2`, `all/2`, `takewhile/2`, `dropwhile/2`, `partition/2`,
`flatmap/2`) via `HO_BIF_REGISTRY` and `HoBifTable`. These use
`HoBifFn = fn(&mut dyn BifProcess, &[Term]) -> Result<Term, Exception>` so
the BIF body can call `process.apply_fun()` to invoke the user-supplied fun.

v0.4 A4 also completes the `==` vs `=:=` cleanup (post-mortem #3): all key/
search BIFs now use `Term::cmp_equiv_eq` (BEAM `==` with numeric coercion)
instead of Rust `==` (which was `=:=`). The change is latent until `Repr::Float`
appears in practice but is correct by construction.

## Scope

- All `lists:*` BIFs required for OTP gen_server, supervisor, and gen_statem to
  load and run correctly under DREAM at v0.3.
- `#[bif]`-annotated implementations; no hand-written dispatch table entries.
- BEAM-faithful error semantics: `badarg` on wrong arity or wrong type, matching C BEAM.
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
- **`sort/2`, `usort/2`** (Fun-comparator forms). Engineering reason: same as
  `merge/3`/`umerge/3` -- the Fun must be called back into the interpreter.
  `HoBifFn` handles 1-arg funs; the sort Fun comparator takes 2 args and
  integrates with Rust's sort comparator, which requires a separate adaptor.
  Deferred to v0.4+.
- **`merge/3` and `umerge/3`** (Fun-comparator forms). The Fun comparator must
  be called at every comparison point inside the merge loop; the current
  `HoBifFn` model makes this awkward. NOT registered; the interpreter returns
  `undef` on attempted call. Deferred to v0.4+.
- **`filtermap/2`, `zipwith/3`, `zipwith3/4`** -- `filtermap` requires a
  fun returning `false | {true, Val}`; deferred to a v0.4 follow-up alongside
  the extended oracle entries. `zipwith` variants not yet in load-bearing set.
- **Higher-order oracle entries** -- the 11 HO BIFs ship with unit tests using
  a `StubProcess`; differential oracle entries (`lists_oracle.toml`) for HO
  BIFs require `.beam` fixtures with real funs, deferred to a v0.4 follow-up
  once `.beam`-level fun construction (make_fun3/closure lowering) is exercised.

## Definition of done

- [x] Load-bearing `lists:*` BIFs implemented (38 entries in BIF_REGISTRY
      across construction, search/lookup, sort/merge, sequence, key ops, zip).
- [x] `#[bif]`-annotated; no hand-written dispatch boilerplate.
- [x] BEAM-faithful error semantics on type errors: `badarg` for the BIF-class
      functions, `function_clause` for the single-head-clause pure-Erlang
      accessors (`last/1`, `nth/2`, `droplast/1`, `min/1`, `max/1`).
- [x] Per-BIF oracle entries committed (94 entries in
      `tests/oracles/lists_oracle.toml`; verified against OTP 28.3, including
      exception class+reason and cross-type numeric coverage).
- [x] All workspace gates green (fmt, clippy, build, test, check-layers).
- [x] No regressions in existing test suite.
- [x] Release-readiness walk at Z3 confirms the 7-item ADR 0005 checklist (clean).
- [x] v0.4 A4: 11 higher-order BIFs implemented in `HO_BIF_REGISTRY` /
      `HoBifTable`; all 18 unit tests pass.
- [x] `==` vs `=:=` per OTP: key/search BIFs (`keyfind`, `keysearch`,
      `keymember`) use `cmp_equiv_eq` (BEAM `==`, `CMP_EQ`); `member/2` uses
      `=:=` (OTP `eq()` -- no int/float coercion); `usort`/`umerge` dedup under
      `==`; `subtract/2` matches under `=:=`.
- [x] v0.4 A4: interpreter dispatch wired (interp checks HO BIF tables as
      third fallback in `CallExt` / `CallExtOnly`).
- [ ] HO BIF oracle entries (deferred; need `.beam` fixtures with real funs).

## Performance budget

- **Per-BIF call overhead**: O(1) dispatch via `#[bif]` table; matches
  `dreamvm-bif-erlang` baseline.
- **Sorting (`lists:sort/1-2`)**: O(n log n) via Rust's `sort_unstable`; measure
  at criterion harness against C BEAM on a 10k-element list.
- **Benchmarks**: criterion harness; baselines established as part of the B-chunk
  implementation.

## Test strategy

- **Differential oracle**: 94 entries in `tests/oracles/lists_oracle.toml`
  against OTP 28.3, verified green by `cargo xtask gen-lists-oracle`, which
  spot-checks representative values, the `function_clause` error class+reason
  (`last([])`, `nth(5, ...)`), and cross-type `==`/`=:=` (`usort`, `umerge`,
  `member`) against live `erl`. Coverage: 38 BIFs shipped; every BIF has at
  least one happy-path entry and error-path entries (with class+reason) for the
  common cases. Cross-type numeric `==`/`=:=` is additionally pinned by the
  `cross_type_numeric` integration test, since the oracle TOML parser does not
  yet accept float literals.
- **Oracle gap (v0.3 scope boundary)**: higher-order BIFs (`foldl/3`, `foldr/3`,
  `map/2`, `filter/2`, `filtermap/2`, `foreach/2`, `all/2`, `any/2`, `partition/2`,
  `zipwith*/3-4`), `merge/3`, and `umerge/3` have no oracle entries because they
  are not shipped at v0.3 (engineering reason: `Dispatcher::apply_fun` surface
  needed at layer 7 is not present; deferred to v0.4). Oracle entries land
  alongside the implementation.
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

## Post-v0.4 audit additions

### Higher-order BIF front-guards

`map/2`, `filter/2`, `foldl/3`, `foldr/3`, `foreach/2`, `any/2`, `all/2`,
`takewhile/2`, `dropwhile/2`, `partition/2`, `flatmap/2` now check
`is_function(Fun, Arity)` at the entry guard and raise `error:function_clause`
when the argument is not a fun of the right arity. Previously these BIFs would
raise a less precise error (often `badarg`) or crash. OTP's list BIF stubs have
explicit is_function guards in their Erlang wrappers.

### `lists:reverse/1` error class

`reverse/1` on a non-list argument raises `error:function_clause` (was
`error:badarg`). Verified against live OTP 28.3.

### `lists:sum/1` element error

`sum/1` with a non-number element raises `error:badarith` (was `error:badarg`).
Verified against live OTP 28.3.

## Open questions

- Which exact BIF subset does gen_server require? Enumerate at B-chunk start
  from OTP source (`lib/stdlib/src/gen_server.erl`).
