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

**Phase 3, item 1: `rizer-epmd` scope doc.**

Mirror the `rizer-cookie` / `rizer-erl-ast` cadence: scope doc
declares the v0.1 surface (the four message pairs `ALIVE2_REQ`/
`ALIVE2_RESP`, `PORT_PLEASE2_REQ`/`PORT2_RESP`, `NAMES_REQ`,
`KILL_REQ`), the sans-io state machine shape (per ADR 0002),
the oracle test plan (ADR 0008; the variant for protocol crates
pins message-shape parsing against captured fixtures rather than
encode/decode round-trips), and the v0.1 DoD. Reference:
`erts/doc/guides/erl_dist_protocol.md` (EPMD section) and
`lib/kernel/src/erl_epmd.erl`. Layer 3 in the layer map.

The phase 2 -> 3 reflection routed findings to `docs/by-design.md`
(crate cadence; same-layer DAGs), `docs/design/02-roadmap.md`
(phase 3 sequencing; phase 4 adapter cadence), and
`docs/design/03-axes-of-growth.md` (steward observation). No ADR
amendments earned this phase; the deferred-benchmark posture is
parked in *Open questions* pending phase-3 evidence.

## Up next

- Phase 3, item 2: `rizer-epmd` skeleton at layer 3.
- Phase 3, item 3: state machine + unit tests.
- Phase 3, item 4: ADR 0008 oracle.
- Phase 3, item 5: `v0.1 ready`.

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

- **First foundation crate to hit 1.0.** Five crates now at v0.1
  ready (rizer-symbols, rizer-etf, rizer-beam-format, rizer-cookie,
  rizer-erl-ast). `rizer-etf`'s scope remains the most finite,
  and rizer-erl-ast has now exercised ETF heavily for Dbgi
  consumption with no surface gaps surfaced -- confirming
  rizer-etf as the leading 1.0 candidate. Decide after phase 3
  (the wire-protocol crates) exercises ETF on the distribution
  side too.
- **Deferred-benchmark ADR.** `rizer-beam-format` and
  `rizer-erl-ast` both v0.1-readied with workload-described
  performance budgets and Criterion deferred to v0.2. Whether
  this rises to an ADR depends on whether `rizer-erldist`
  follows the same posture (correctness-first, measure-on-
  consumer-demand) or whether protocol latency forces measured
  budgets at v0.1. Decide after phase 3 closes.

Crate-specific open questions live in the relevant scope doc:
- `docs/crates/rizer-etf.md` -- fuzz target, bulk-binary decode
  benchmark.
- `docs/crates/rizer-beam-format.md` -- owned wrapper, Docs /
  Type / Spec structural decoders, gzip-wrapper inversion,
  performance benchmarks, missing real fixtures.
- `docs/crates/rizer-cookie.md` -- auto-creation, XDG fallback,
  flag/env-var sources, length cap.
- `docs/crates/rizer-erl-ast.md` -- borrowed AST, exhaustive
  TypePredefined enum, streaming printer, position-info
  normalisation, performance benchmarks, fuzz target,
  cross-toolchain real fixtures, builder API, proptest
  generators, OTP-side printer round-trip leg in oracle,
  compile-time integer expressions in type ranges, oracle
  fingerprint depth.

## Recent discoveries

(empty)
