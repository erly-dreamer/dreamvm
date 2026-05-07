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

**Phase 2, item 7: IFF container parser + atom-table pre-decode
for `rizer-beam-format`.**

- Implement `ParsedBeam::parse(&[u8])`: validate the
  `FOR1 / size / BEAM` IFF header, walk chunks (4-byte ASCII id,
  big-endian `u32` size, payload, 0..=3 zero pad to 4-byte
  alignment), reject malformed input via the typed `BeamError`
  variants declared in the skeleton.
- Pre-decode `AtU8` (preferred) or legacy `Atom` chunk into the
  `atoms: Vec<Atom>` field, going through
  `rizer_symbols::Atom::from_utf8` / `from_latin1` for
  construction. `BeamError::AtomTableMissing` if neither chunk
  is present; `BeamError::AtomTableMalformed` if the bytes do
  not decode.
- Mandatory-chunk gate: `BeamError::MandatoryChunkMissing { id }`
  for any of `Code` / `ExpT` / `ImpT` / `StrT` not present.
- Decode unit tests in `tests/decode_unit.rs` covering each
  reject path with hand-constructed canonical bytes.
- Real-fixture test: parse a committed BEAM (reuse one of
  `rizer-symbols`'s fixtures), assert the chunk index includes
  the expected ids and the atom count matches.
- All five gates green.
- Structural chunk decoders for `ExpT` / `ImpT` / `LocT` / `Line`
  / `Attr` / `CInf` / `Dbgi` / `Docs` / `LitT`, the encoder, and
  the differential oracle land in subsequent items per the scope
  doc DoD.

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
