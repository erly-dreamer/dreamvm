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

**Phase 2 item 17: skeleton for `rizer-erl-ast`.**

Scope doc landed at `docs/crates/rizer-erl-ast.md` (item 16).
Next item is the layer-2 skeleton: workspace member, layer map
entry, public type stubs (`Module`, `Form`, `Expr`,
`TypeExpr`, `Anno`, `ParseError`, `parse_forms` /
`parse_form` / `print_module` / `print_form` signatures
returning `unimplemented!()` or a sentinel error), and gates
green. Body decoders + pretty-printer arrive in subsequent
items.

- Mirror `rizer-cookie`'s phase-2 cadence: skeleton (item 12),
  body + tests (item 13), oracle (item 14), v0.1 close
  (item 15). Same shape applies here.
- Depends on `rizer-symbols` (atoms, identity types) and
  `rizer-etf` (Term enum, EtfFloat, BigInt). Layer 2 sibling
  under ADR 0009.
- Definition of done for the skeleton: workspace member added,
  `cargo build --workspace` and `cargo xtask check-layers`
  green, scope doc Status remains `not started` until the body
  is implemented (per `rizer-cookie` cadence: skeleton lands
  first, status bumps later).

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
