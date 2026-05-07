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

**Phase 2, item 8b: `Dbgi` structural dispatch for
`rizer-beam-format`.**

Item 8 is split: 8a (ExpT/ImpT/LocT + Attr/CInf/Docs) landed in
commit e267070. 8b is `Dbgi`; 8c is `Line`; 8d is `LitT`.

- Add `dbgi() -> Option<Result<DebugInfo, BeamError>>` to
  `ParsedBeam`. Decode the `Dbgi` payload (term_to_binary blob
  with leading 131 byte) via `rizer_etf::decode_with_prefix`,
  then dispatch on the term shape:
  - Empty payload (`data.is_empty()`) -> `DebugInfo::Empty`.
  - First byte is `0` -> `DebugInfo::Encrypted { mode, payload }`
    where mode is the length-prefixed UTF-8 mode name and
    payload is the trailing ciphertext (encrypted form does not
    have the 131 ETF prefix).
  - ETF tuple `{debug_info_v1, Backend, Data}` shape -> dispatch
    on `Backend` atom: `erl_abstract_code` ->
    `DebugInfo::Erlang { abstract_code, compile_opts }`,
    `:elixir_erl` -> `DebugInfo::Elixir { metadata, specs }`,
    other -> `DebugInfo::Other { backend, data }`.
  - Unexpected shape -> `BeamError::UnexpectedTermShape { chunk:
    *b"Dbgi", detail }`.
- Reject paths: bad encrypted-form length prefix, ETF decode
  failure, non-tuple top-level term, tuple arity != 3, missing
  `debug_info_v1` head atom, non-atom backend.
- Tests in `tests/decode_unit.rs` for each path (Empty, Encrypted,
  Erlang backend, Elixir backend, Other backend, every reject).
  Real-fixture test that decodes test_simple.beam's Dbgi chunk
  and asserts the Erlang variant.
- All five gates green.
- 8c (Line) and 8d (LitT) follow.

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
