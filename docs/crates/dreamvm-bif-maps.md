# dreamvm-bif-maps

Status: not started
Milestone: v0.3
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The complete `maps:*` BIF set for DREAM, implemented on the `#[bif]` macro from
`dreamvm-bif-macro`. Covers approximately 30 BIFs including `maps:get/2`,
`maps:find/2`, `maps:put/3`, `maps:remove/2`, `maps:merge/2`, `maps:keys/1`,
`maps:values/1`, `maps:to_list/1`, `maps:from_list/1`, `maps:size/1`,
`maps:is_key/2`, `maps:update/3`, `maps:fold/3`, `maps:map/2`, `maps:filter/2`,
and the full OTP `maps` module surface required for v0.3. Erlang map literals in
`.beam` files are represented as `Term::Map`; these BIFs operate on that
representation.

## Scope

- All `maps:*` BIFs required for OTP behaviours (gen_server, supervisor,
  gen_statem) and for Phoenix-stack modules to load and run at v0.3.
- `#[bif]`-annotated implementations; no hand-written dispatch.
- BEAM-faithful error semantics: `{badkey, Key}` on missing key where OTP
  raises it; `badarg` on type errors.
- Differential oracle entries for each BIF (ADR 0008).

## Out of scope

### Out of domain

- **Map pattern matching syntax.** Desugared by the Erlang compiler to BIF calls
  before bytecode; not a BIF concern.
- **ETS-backed maps.** `dreamvm-ets` is a separate crate.

### Deferred (with engineering reason)

- **`maps:intersect*` and `maps:merge_with/3` (OTP 24+).** Deferred to v0.4.
  Engineering reason: not required by the v0.3 OTP-behaviour acceptance test;
  add when a consumer exercises them.

## Definition of done

- [ ] All `maps:*` BIFs required by gen_server, supervisor, gen_statem and the
      core Phoenix modules implemented and passing the differential oracle.
- [ ] `#[bif]`-annotated; no hand-written dispatch boilerplate.
- [ ] BEAM-faithful `badkey` and `badarg` semantics.
- [ ] Scope doc at `Status: ready` with release-readiness checklist clean.
- [ ] All workspace gates green (fmt, clippy, build, test, check-layers).
- [ ] Per-BIF oracle entries committed.
- [ ] No regressions in existing test suite.

## Performance budget

- **Per-BIF call overhead**: O(1) dispatch via `#[bif]` table.
- **Map operations**: O(1) amortised for get/put/remove on the underlying
  `HashMap<Term, Term>`; O(n) for fold/map/filter. Measure at criterion against
  C BEAM on a 1k-key map.
- **Benchmarks**: criterion harness; baselines established in the B-chunk.

## Test strategy

- **Differential oracle**: each BIF has an oracle entry from pinned OTP (ADR 0008).
- **Constructed-input tests**: missing-key (`badkey`) and type-error (`badarg`) paths.
- **Real fixtures**: integration via OTP-behaviour `.beam` files that use maps
  internally.

## Runtime stance

Sans-io. Pure functional over `Term` values. No async, no I/O, no tokio.
Layer-6 crate per ADR 0002.

## Dependencies (v0.3)

- `dreamvm-term` (path dep) -- `Term` including `Term::Map`.
- `dreamvm-bif-traits` (path dep) -- `BifTable` + `#[bif]` dispatch surface.
- `dreamvm-bif-macro` (proc-macro, compile-time only) -- `#[bif]` attribute.

## Open questions

- Does `Term::Map` use a sorted vec (for small maps, matching OTP's "flatmap"
  optimization) or always a `HashMap`? Coordinate with `dreamvm-term` at B-chunk
  start -- the map representation must match what the loader decodes from `.beam`
  literals.
