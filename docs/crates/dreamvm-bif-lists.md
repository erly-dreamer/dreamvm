# dreamvm-bif-lists

Status: ready
Milestone: v0.3 (A1 implementation landed; release-readiness walk at Z3)
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The load-bearing subset of OTP's `lists:*` module for DREAM, implemented on
the `#[bif]` macro from `dreamvm-bif-macro`. v0.3 ships 38 BIFs covering
construction (`reverse`, `append`, `concat`, `flatten`, `last`, `nth`,
`nthtail`, `prefix`, `suffix`, `subtract`, `delete`, `droplast`, `duplicate`),
search / lookup (`member`, `keyfind`, `keysearch`, `keymember`, `keystore`,
`keydelete`, `keyreplace`, `keytake`), sort / merge (`sort/1`, `sort/2`,
`keysort`, `usort/1`, `usort/2`, `merge/2`, `umerge/2`), sequence + reductions
(`seq/2`, `seq/3`, `min`, `max`, `sum`), and zip (`zip`, `unzip`, `zip3`,
`unzip3`). Higher-order functions (`map`, `foldl`, `foldr`, `filter`, ...) are
deferred to v0.4 -- see "Out of scope > Deferred". Each BIF is `#[bif]`-
annotated; the macro generates the dispatch table entries.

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
  ships the load-bearing subset (reverse, append, concat, flatten, last, nth,
  nthtail, prefix, suffix, subtract, delete, droplast, duplicate; member,
  keyfind/keysearch/keymember/keystore/keydelete/keyreplace/keytake; sort,
  keysort, usort, merge, umerge; seq, min, max, sum; zip, unzip, zipwith).
  Remaining `lists` BIFs land in v0.4 when the broader OTP stdlib is exercised.
  Engineering reason: deliver what the v0.3 acceptance test requires; add the
  rest when they are exercised.
- **Higher-order functions** (`foldl/3`, `foldr/3`, `map/2`, `flatmap/2`,
  `filter/2`, `filtermap/2`, `partition/2`, `foreach/2`, `all/2`, `any/2`,
  `zipwith*/3-4`). Engineering reason: the `#[bif]` macro currently generates
  wrappers with signature `fn(process, args) -> Term`; there is no surface for
  a BIF to re-enter the dispatcher with a `Term`-fun. Resolving requires a
  `Dispatcher::apply_fun` surface on the interpreter (layer 7), which cannot
  be called from a layer-6 BIF without a circular dependency. Lands alongside
  the v0.4 `dreamvm-interp` opcode-coverage / fun-invocation work.
- **`merge/3` and `umerge/3`** (Fun-comparator forms). Same engineering reason
  as higher-order functions: the Fun argument must be called back into the
  interpreter. These MFAs are NOT registered in BIF_REGISTRY; the interpreter
  returns `undef` on attempted call, which is BEAM-faithful for unimplemented
  functions. Lands at v0.4 alongside `Dispatcher::apply_fun`.

## Definition of done

- [x] Load-bearing `lists:*` BIFs implemented (38 entries in BIF_REGISTRY
      across construction, search/lookup, sort/merge, sequence, key ops, zip).
- [x] `#[bif]`-annotated; no hand-written dispatch boilerplate.
- [x] BEAM-faithful `badarg` semantics on type errors.
- [x] Per-BIF oracle entries committed (82 entries in
      `tests/oracles/lists_oracle.toml`; verified against OTP 28.3).
- [x] All workspace gates green (fmt, clippy, build, test, check-layers).
- [x] No regressions in existing test suite.
- [ ] Release-readiness walk at Z3 confirms the 7-item ADR 0005 checklist.

## Performance budget

- **Per-BIF call overhead**: O(1) dispatch via `#[bif]` table; matches
  `dreamvm-bif-erlang` baseline.
- **Sorting (`lists:sort/1-2`)**: O(n log n) via Rust's `sort_unstable`; measure
  at criterion harness against C BEAM on a 10k-element list.
- **Benchmarks**: criterion harness; baselines established as part of the B-chunk
  implementation.

## Test strategy

- **Differential oracle**: 82 entries in `tests/oracles/lists_oracle.toml`
  against OTP 28.3, verified green by `cargo xtask gen-lists-oracle` (spot-checks
  `reverse`, `sort`, `member`). Coverage: 38 BIFs shipped; every BIF has at
  least one happy-path entry and the error paths (badarg) for the common cases.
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

## Open questions

- Which exact BIF subset does gen_server require? Enumerate at B-chunk start
  from OTP source (`lib/stdlib/src/gen_server.erl`).
