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

**Phase 2 item 16: scope doc for `rizer-erl-ast` (last
phase-2 crate).**

Four phase-2 crates land in this order: rizer-etf,
rizer-beam-format, rizer-cookie -- all at `v0.1 ready`.
rizer-erl-ast closes phase 2.

- Erlang abstract format AST + parser from the form list inside
  a `Dbgi` blob. References: `lib/stdlib/src/erl_parse.yrl`,
  `erl_parse(3)` in OTP, plus our existing
  `DebugInfo::Erlang { abstract_code, compile_opts }` produced
  by `rizer-beam-format`.
- Bigger crate than rizer-cookie -- abstract-form shape is
  non-trivial; round-trip property and structural pretty
  printing are real work.
- Depends on `rizer-symbols` and `rizer-etf` (Dbgi term -> form
  list). Layer 2 sibling under ADR 0009 (no consumer of
  `rizer-beam-format` from this crate; consumers do the chunk
  read first and hand the abstract_code Term to us).
- Per ADR 0005 the scope doc lands first. Subsequent items:
  skeleton, implementation, oracle, v0.1 closeout.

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
