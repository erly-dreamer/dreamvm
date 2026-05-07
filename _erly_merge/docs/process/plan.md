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

**Phase 2 item 18: parser body + unit tests for `rizer-erl-ast`.**

Skeleton landed (item 17): every public type declared, every
`ParseError` variant declared, `parse_forms` / `parse_form` /
`print_module` / `print_form` bodied with `todo!()`. All five
gates green.

Item 18 fills in:

- The `parse_forms` / `parse_form` bodies: walk the input
  `Term`, match each absform tuple shape, build typed `Form` /
  `Expr` / `TypeExpr` values. Every form, expression, type, and
  qualifier variant declared in the skeleton must round-trip a
  parse-success unit test from a hand-built `Term`.
- The `print_module` / `print_form` bodies: emit
  syntactically-valid Erlang source per the equivalence relation
  in the scope doc.
- Per-`ParseError`-variant unit tests: hand-built malformed
  `Term`, expected error variant out.

The differential oracle and v0.1 closeout follow as items 19
and 20 (mirroring `rizer-cookie` items 14 and 15).

Status field in `docs/crates/rizer-erl-ast.md` bumps from
`not started` to `in progress` when item 18 starts.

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

- **First foundation crate to hit 1.0.** Four crates at v0.1
  ready (rizer-symbols, rizer-etf, rizer-beam-format,
  rizer-cookie). `rizer-etf`'s scope is the most finite of the
  four; likeliest 1.0 candidate after rizer-erl-ast lands and
  exercises ETF for Dbgi consumption. Confirm or revise after
  phase 2 closes.

Crate-specific open questions live in the relevant scope doc:
- `docs/crates/rizer-etf.md` -- fuzz target, bulk-binary decode
  benchmark.
- `docs/crates/rizer-beam-format.md` -- owned wrapper, Docs /
  Type / Spec structural decoders, gzip-wrapper inversion,
  performance benchmarks, missing real fixtures.
- `docs/crates/rizer-cookie.md` -- auto-creation, XDG fallback,
  flag/env-var sources, length cap.

## Recent discoveries

(empty)
