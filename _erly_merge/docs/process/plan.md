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

**Phase 2, item 8: structural chunk decoders for
`rizer-beam-format`.**

- Implement decoders for the chunks the scope doc commits to
  beyond the IFF container + atom table:
  - `ExpT` / `ImpT` / `LocT`: index-table walks producing
    `Vec<Export>` / `Vec<Import>` / `Vec<Local>`.
  - `Line`: line-table v0/v1/v2 layout into `LineTable`.
  - `Attr` / `CInf` / `Docs`: ETF blob via `rizer_etf::decode_term`,
    returned as a `Term` (no further structural decode).
  - `Dbgi`: structural dispatch on the `Backend` atom into the
    `DebugInfo` enum (`Erlang` / `Elixir` / `Other` / `Encrypted`
    / `Empty`).
  - `LitT`: detect the OTP-27/OTP-28 compression toggle by the
    leading `u32` (0 = uncompressed; nonzero = original-size header
    for zlib-deflated body); inflate via `flate2`; decode
    `<<NumLits:32, [<<N:32, Term:N/binary>>]>>` into `Vec<Term>`.
- Tests in `tests/decode_unit.rs` for each decoder's reject paths
  (truncation, ETF-decode failure, unexpected term shape).
  Real-fixture tests in `tests/decode_realfixture.rs` for each
  chunk that's present in the committed fixtures.
- All five gates green.
- The encoder + differential oracle (item 9) and v0.1 closeout
  (item 10) land subsequently per the scope doc DoD.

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

Crate-specific open questions (fuzz target, bulk-binary decode
benchmark) live in `docs/crates/rizer-etf.md`.

## Recent discoveries

(empty)
