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

**Phase 2: `rizer-etf` scope doc.**

Write `docs/crates/rizer-etf.md` declaring what the crate covers,
what it doesn't, and the definition of done for v0.1. Decode comes
first (reading ETF bytes, widening legacy `PID_EXT` / `NEW_PORT_EXT`
/ `NEW_REFERENCE_EXT` / `ATOM_EXT` / `SMALL_ATOM_EXT` to canonical
forms in `rizer-symbols`); encode is new work that unblocks
distribution. Differential testing via a committed oracle generated
by `cargo xtask gen-etf-oracle` (ADR 0008 pattern).

Definition of done: scope doc written with the standard sections
(What, Scope, Out of scope, DoD v0.1, Performance budget, Test
strategy, Runtime stance); layer assignment declared (layer 2,
depends on `rizer-symbols`); open questions surfaced; all five
gates green after the doc-only change.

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
  given its finite scope. Confirm or revise during phase 2.

## Recent discoveries

(empty)
