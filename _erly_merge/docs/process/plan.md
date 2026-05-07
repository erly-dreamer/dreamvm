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

**Phase 2, item 6: skeleton for `rizer-beam-format` at layer 3.**

- Cargo manifest, layer-map entry under
  `crates/xtask/src/main.rs::layer_map` (depends on
  `rizer-symbols`, `rizer-etf`; layer 3, above `rizer-etf` since
  ADR 0001's strict sibling rule forbids same-layer deps).
- Module skeleton matching the scope doc's surface:
  `iff` (container parse + `BeamError`), `chunk` (decoders), and
  `lib.rs` re-exports. No real implementation yet -- empty
  modules with the public types declared so downstream items can
  be staged independently.
- All five gates green at the end (`cargo build`,
  `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`, `cargo fmt --check --all`,
  `cargo xtask check-layers`).
- The IFF parser, atom-table pre-decode, structural chunk
  decoders, encoder, and oracle land in subsequent items per the
  scope doc DoD; they are not in scope for the skeleton commit.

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
- **ADR 0001 strict-sibling rule vs same-layer DAG.** Authoring
  the `rizer-beam-format` scope doc surfaced that ADR 0001's
  rule (`>=` rejection in `cmd_check_layers`) forces
  cascade-renumbers wherever a "uses" relationship exists between
  same-tier crates. Cargo already prevents cycles; relaxing the
  rule to "no upward deps; same-layer DAGs OK" would model the
  natural format-reader / protocol shape without sacrificing the
  upward-dep guarantee. The strict rule's defense ("inconvenience
  is the signal to push the shared dependency down a layer") is
  about *shared types*, not *services consumed*. Decide via
  amend-ADR-0001 or supersede when it becomes painful enough or
  when another sibling-dep landing forces a renumber. For now
  honoring the strict rule by placing `rizer-beam-format` at
  layer 3.

Crate-specific open questions (fuzz target, bulk-binary decode
benchmark) live in `docs/crates/rizer-etf.md`.

## Recent discoveries

(empty)
