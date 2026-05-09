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

**(Pause point -- phase 6 closed.)** Fourteen foundation /
protocol crates now at v0.1 ready (rizer-symbols, rizer-etf,
rizer-beam-format, rizer-cookie, rizer-erl-ast, rizer-epmd,
rizer-erldist, rizer-rpc, rizer-spec, rizer-beam-diff,
rizer-spec-diff, rizer-appup, rizer-relup, rizer-release) plus
two protocol adapters (rizer-epmd-blocking,
rizer-erldist-blocking) and two application crates
(rizer-cluster, rizer-explorer) -- eighteen v0.1 deliverables
across the workspace.

Phase 7 (HCR safety primitives consumer: rizer-code-server-
model + rizer-hcr-safety) is the next phase. Pull into *Now*
when work begins.

## Up next

- **`rizer-erl-term` foundation crate** plus the v0.2 sweep
  adding `from_source_bytes` entry points to rizer-appup,
  rizer-relup, and rizer-release. The forcing function is
  now confirmed by all three consumers having shipped at
  v0.1. See *Open questions*.
- **ADR 0008 amendment for view-crate oracle inheritance.**
  Threshold from the existing open question is now hit:
  five view-style crates (rizer-beam-diff, rizer-spec-diff,
  rizer-appup, rizer-relup, rizer-release) ship without
  their own differential oracle in the ADR 0008 strict
  sense, inheriting upstream coverage from rizer-beam-format
  / rizer-etf and supplementing with property tests +
  real-fixture corpora. The pattern earns a written ADR
  amendment.
- **Phase 7 kickoff** -- start with `rizer-code-server-model`
  scope doc.

## Eventually

Phases 7-11 of `docs/design/02-roadmap.md`. Detail there, not
here. Pull items into *Now* as they come into view.

## End state

`rizer` is "as far as we want to take it" when the foundations
have proved solid through real use, the applications worth
building exist (cluster explorer, HCR safety, possibly more),
and the maintenance burden is sustainable. There is no formal
finish line; the maintainer declares done. Until then, the loop
runs.

## Open questions

- **First foundation crate to hit 1.0.** Fourteen foundation
  / protocol crates now at v0.1 ready (rizer-symbols,
  rizer-etf, rizer-beam-format, rizer-cookie, rizer-erl-ast,
  rizer-epmd, rizer-erldist, rizer-rpc, rizer-spec,
  rizer-beam-diff, rizer-spec-diff, rizer-appup, rizer-relup,
  rizer-release) plus two protocol adapters and two
  application crates. `rizer-etf` is the confirmed leading
  1.0 candidate: phase 3 exercised it on the distribution
  side via `rizer-erldist` and `rizer-rpc` with no surface
  gaps surfaced; phase 6 re-exercised it as the ETF-Term
  carrier under three new consumers (rizer-appup, rizer-
  relup, rizer-release) with no surface gaps. Pre-1.0
  stewardship still permits design changes; the trigger to
  bump 1.0 is a consumer that wants the SemVer / Hyrum's
  Law contract ADR 0007 names. No such consumer exists yet;
  revisit when one appears.
- **View-/diff-crate oracle-inheritance pattern (ADR 0008
  amendment, now earned).** Five view-style crates have
  shipped without a dedicated differential oracle: rizer-
  beam-diff (inherits rizer-beam-format), rizer-spec-diff
  (inherits rizer-spec + rizer-beam-format), rizer-appup
  (inherits rizer-etf via the file:consult probe), rizer-
  relup (inherits rizer-etf via the same), rizer-release
  (inherits rizer-beam-format + rizer-etf, with
  hand-constructed tarball bytes for the walker layer).
  rizer-spec itself ships its own oracle because its
  absform-decode path is structurally non-trivial. The
  pattern was previously documented per-scope-doc only;
  with five exemplars, the ADR amendment earns its place.
  Tracked in *Up next*.
- **`rizer-erl-term` foundation crate.** `rizer-appup`,
  `rizer-relup`, and `rizer-release` all parse Erlang term-
  source-text files (`.appup`, `.relup`, `.rel` -- consumed
  by `file:consult/1`). v0.1 of each ships `from_term` only,
  taking `&rizer_etf::Term` and leaving the source-bytes-to-
  term step to consumers. The foundation case for a shared
  layer-2 `rizer-erl-term` (the `file:consult/1`-acceptable
  subset of Erlang source: literal terms with `'` quoting,
  binaries, lists, tuples, maps, comments stripped) is now
  fully earned -- three confirmed consumers, fourth
  anticipated (`rizer-app-resource` for `.app` files). Land
  `rizer-erl-term` plus a v0.2 sweep adding
  `from_source_bytes` to the three crates. Tracked in
  *Up next*.
- **`LowLevelInstruction` consolidation.** rizer-relup
  defines a strict-subset enum to type-enforce the relup
  invariant; rizer-appup defines a unified enum carrying
  both high-level and low-level. Reconciliation
  (probably splitting rizer-appup::Instruction into
  HighLevel + LowLevel + a sum) earns its place when
  rizer-hcr-safety confirms which representation
  consumers prefer. Not earned at v0.1.
- **Deferred-benchmark ADR.** All three protocol crates and
  most format crates v0.1-readied with workload-described
  performance budgets and Criterion deferred to v0.2.
  Pattern is consistent across most crates. ADR not yet
  earned -- a future crate that breaks the pattern (must
  measure at v0.1 because a consumer's latency budget
  forces it) is the contrast point that earns the ADR.

Crate-specific open questions live in the relevant scope doc:
- `docs/crates/rizer-etf.md` -- fuzz target, bulk-binary decode
  benchmark.
- `docs/crates/rizer-beam-format.md` -- owned wrapper, Docs /
  Type / Spec structural decoders, gzip-wrapper inversion,
  performance benchmarks, missing real fixtures.
- `docs/crates/rizer-cookie.md` -- auto-creation, XDG fallback,
  flag/env-var sources, length cap, atomic file creation.
- `docs/crates/rizer-erl-ast.md` -- borrowed AST, exhaustive
  TypePredefined enum, streaming printer, position-info
  normalisation, performance benchmarks, fuzz target,
  cross-toolchain real fixtures, builder API, proptest
  generators, OTP-side printer round-trip leg in oracle.
- `docs/crates/rizer-epmd.md` -- persistent-connection handle
  shape, streaming decode, legacy ALIVE_REQ, EPMD_DUMP_REQ /
  STOP_REQ, rizer-symbols-typed surface, EPMD address
  override, proptest generators.
- `docs/crates/rizer-erldist.md` -- atom cache + fragments,
  full mandatory-flag enforcement, dynamic-name initiator
  path, simultaneous-connection tiebreak, MD5 dependency
  posture, iterator-return shape, cross-version peers oracle.
- `docs/crates/rizer-rpc.md` -- send-all-then-poll batching,
  `erpc` integration, oracle reply-match coverage, dropped
  `{badrpc, _}` and `nodes/0` empty-list scenarios.
- `docs/crates/rizer-appup.md` -- regex-engine integration,
  comment-preserving CST, OTP-version-bump real fixtures.
- `docs/crates/rizer-relup.md` -- LowLevelInstruction
  consolidation (paired with appup), Descr term shape,
  systools-generated real-fixture corpus.
- `docs/crates/rizer-release.md` -- `Release<'a>` lifetime
  ergonomics (owned wrapper), rizer-relup integration,
  typed `.app` file parsing, path-canonicalisation policy,
  Mix release shape variations, typed `.script`/`.boot`
  parsing.

## Recent discoveries

(empty)
