# dreamvm-bif-lists

Status: not started
Milestone: v0.3
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The complete `lists:*` BIF set for DREAM, implemented on the `#[bif]` macro from
`dreamvm-bif-macro`. Covers approximately 80 BIFs including `lists:map/2`,
`lists:foldl/3`, `lists:foldr/3`, `lists:filter/2`, `lists:sort/1-2`,
`lists:keysort/2`, `lists:member/2`, `lists:reverse/1-2`, `lists:flatten/1-2`,
`lists:append/1-2`, `lists:nth/2`, `lists:last/1`, and the full OTP `lists` module
surface required for the v0.3 OTP-behaviours target. Each BIF is implemented as a
`#[bif]`-annotated function; the macro generates the dispatch table entries.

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
  targets the BIFs consumed by gen_server / supervisor / gen_statem. Remaining
  `lists` BIFs land in v0.4 when the broader OTP stdlib is exercised. Engineering
  reason: implementing 80 BIFs before a consumer exists is premature; deliver
  what the v0.3 acceptance test requires, add the rest when they are exercised.

## Definition of done

- [ ] All `lists:*` BIFs required by gen_server, supervisor, gen_statem implemented
      and passing the differential oracle against pinned OTP.
- [ ] `#[bif]`-annotated; no hand-written dispatch boilerplate.
- [ ] BEAM-faithful `badarg` semantics on type errors.
- [ ] Scope doc at `Status: ready` with release-readiness checklist clean.
- [ ] All workspace gates green (fmt, clippy, build, test, check-layers).
- [ ] Per-BIF oracle entries committed.
- [ ] No regressions in existing test suite.

## Performance budget

- **Per-BIF call overhead**: O(1) dispatch via `#[bif]` table; matches
  `dreamvm-bif-erlang` baseline.
- **Sorting (`lists:sort/1-2`)**: O(n log n) via Rust's `sort_unstable`; measure
  at criterion harness against C BEAM on a 10k-element list.
- **Benchmarks**: criterion harness; baselines established as part of the B-chunk
  implementation.

## Test strategy

- **Differential oracle**: each BIF has an oracle entry generated from pinned OTP
  (ADR 0008). Oracle generation follows the `gen-bif-oracle` subcommand pattern.
- **Constructed-input tests**: type-error paths (`badarg`) for each BIF.
- **Real fixtures**: integration via `ring.beam` and OTP-behaviour `.beam` files
  (these exercise `lists` indirectly).

## Runtime stance

Sans-io. Pure functional over `Term` values. No async, no I/O, no tokio.
Layer-6 crate per ADR 0002.

## Dependencies (v0.3)

- `dreamvm-term` (path dep) -- `Term` is the argument and return currency.
- `dreamvm-bif-traits` (path dep) -- `BifTable` trait + `#[bif]` dispatch surface.
- `dreamvm-bif-macro` (proc-macro, compile-time only) -- `#[bif]` attribute.

## Open questions

- Which exact BIF subset does gen_server require? Enumerate at B-chunk start
  from OTP source (`lib/stdlib/src/gen_server.erl`).
