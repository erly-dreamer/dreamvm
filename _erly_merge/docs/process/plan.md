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

**Phase 2, item 5: scope doc for `rizer-beam-format`.**

- Per the roadmap, `rizer-beam-format` is the next phase-2 crate:
  BEAM IFF container + chunk readers (AtU8, ExpT, ImpT, Attr,
  CInf, Dbgi, Docs, LitT, Line, Type, Spec).
- Write `docs/crates/rizer-beam-format.md` covering: what the
  crate is, scope (chunk set, decode + encode entry points),
  out of scope, definition of done for v0.1, performance budget,
  test strategy (real fixtures, oracle vs beam_lib, property
  tests), runtime stance (sans-io).
- No code yet. Scope doc first, per ADR 0005.

## Eventually

Phases 2-11 of `docs/design/02-roadmap.md`. Detail there, not
here. Pull items into *Soon* as they come into view.

## End state

`rizer` is "as far as we want to take it" when the foundations
have proved solid through real use, the applications worth
building exist (cluster explorer, HCR safety, possibly more),
and the maintenance burden is sustainable. There is no formal
finish line; the maintainer declares done. Until then, the loop
runs.

## Open questions

- **First foundation crate to hit 1.0.** Likely `rizer-etf`
  given its finite scope and that v0.1 is now complete. Confirm
  or revise after `rizer-beam-format` lands and uses `rizer-etf`
  in anger.
- **1 MB decode throughput at ~80 MB/s.** The benchmark is a
  list of atom-heavy small terms. The 200 MB/s budget was for
  bulk binary payloads. Revisit when a real Dbgi-heavy workload
  (e.g. a large compiled form) is benchmarked; that path skips
  most atom allocation.

## Recent discoveries

(empty)
