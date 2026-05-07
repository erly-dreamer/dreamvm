# rizer plan

The rolling-resolution plan. Detail decreases with distance from
*Now*. Past items are pruned; the doc is forward-looking.

Target: <=150 lines. Far-term sections stay short by design --
detail in *Eventually* is a smell.

See `loop.md` for how to update this file.

## Update protocol

- Work moves *out* of *Now* when complete (deleted, not struck
  through).
- Items move *into* *Now* from *Up next* when work begins.
- *Recent discoveries* gets distilled and emptied at each loop
  step. A non-empty discoveries section after a commit means the
  loop was not followed.
- *Eventually* mostly points at the roadmap; do not duplicate
  the roadmap here.

## Now

**Phase 2 close.**

All five phase-2 crates are now `v0.1 ready`:

- rizer-etf
- rizer-beam-format
- rizer-cookie
- rizer-erl-ast (closed at item 20: 8 implementation slices,
  comprehensive review, 301 unit tests + 95-entry differential
  oracle + real-fixture end-to-end test against
  `test_simple.beam`)

Phase 2 was the BEAM-format-readers tier: anyone can now open a
`.beam`, walk its chunks, encode and decode any term, parse
abstract Erlang from a `Dbgi` blob, and read an Erlang cookie
file. Phase 3 (sans-io wire protocols: rizer-epmd, rizer-erldist,
rizer-rpc) opens next.

Before phase 3 begins, run the **phase-boundary reflection**
documented in `loop.md` (five questions: what did this phase
teach us about how rizer wants to be built; does the roadmap
still feel right; axes-of-growth observations; ADRs to amend or
supersede; anything in *Eventually* sharp enough to promote).
Then move *Now* to phase 3 item 1 (rizer-epmd scope doc, per
the rizer-cookie cadence).

## Eventually

Phases 3-11 of `docs/design/02-roadmap.md`. Detail there, not
here. Pull items into *Now* as they come into view.

## End state

`rizer` is "as far as we want to take it" when the foundations
have proved solid through real use, the applications worth
building exist (cluster explorer, HCR safety, possibly more),
and the maintenance burden is sustainable. There is no formal
finish line; the maintainer declares done. Until then, the loop
runs.

## Open questions

- **First foundation crate to hit 1.0.** Five crates now at v0.1
  ready (rizer-symbols, rizer-etf, rizer-beam-format, rizer-cookie,
  rizer-erl-ast). `rizer-etf`'s scope remains the most finite,
  and rizer-erl-ast has now exercised ETF heavily for Dbgi
  consumption with no surface gaps surfaced -- confirming
  rizer-etf as the leading 1.0 candidate. Decide after phase 3
  (the wire-protocol crates) exercises ETF on the distribution
  side too.

Crate-specific open questions live in the relevant scope doc:
- `docs/crates/rizer-etf.md` -- fuzz target, bulk-binary decode
  benchmark.
- `docs/crates/rizer-beam-format.md` -- owned wrapper, Docs /
  Type / Spec structural decoders, gzip-wrapper inversion,
  performance benchmarks, missing real fixtures.
- `docs/crates/rizer-cookie.md` -- auto-creation, XDG fallback,
  flag/env-var sources, length cap.
- `docs/crates/rizer-erl-ast.md` -- borrowed AST, exhaustive
  TypePredefined enum, streaming printer, position-info
  normalisation, performance benchmarks, fuzz target,
  cross-toolchain real fixtures, builder API, proptest
  generators, OTP-side printer round-trip leg in oracle,
  compile-time integer expressions in type ranges, oracle
  fingerprint depth.

## Recent discoveries

(empty)
