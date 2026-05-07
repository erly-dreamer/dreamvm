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

**Phase 2, item 4: `rizer-etf` encode + ADR 0008 oracle.**

- Per-tag encoders mirroring the decoders. Encoder always emits
  canonical OTP-26+ shapes.
- `encode_with_prefix` and `encode_term` entry points.
- Full encode-decode round-trip property tests across all
  variants.
- `cargo xtask gen-etf-oracle` driving `oracles/etf/probe.erl`
  over a curated input set of Erlang source terms; oracle
  committed at `crates/rizer-etf/tests/fixtures/etf_oracle.toml`;
  test asserts our encoder/decoder match OTP's `term_to_binary/1`
  and `binary_to_term/1` byte-for-byte.
- Bench numbers landed in the scope doc's perf budget.
- Scope doc bumped to `v0.1 ready`.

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
