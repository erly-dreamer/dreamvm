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

**(Pause point.)** Phase 7 scope docs landed:
`rizer-code-server-model` (layer 5; static model of BEAM
code-server load/purge/age rules) and `rizer-hcr-safety`
(layer 7; the HCR analyzer consuming everything from
phase 6 plus rizer-code-server-model). Both at
`Status: design (skeleton + body land next)`. Architecture
diagram updated to show rizer-code-server-model alongside
rizer-erldist-blocking at layer 5 and to reflect the
multi-input shape rizer-hcr-safety consumes.

**Phase 7 implementation paused; do not start the body
work without explicit go-ahead.** When work resumes, the
order is rizer-code-server-model first (it's the
prerequisite rizer-hcr-safety consumes), then
rizer-hcr-safety. Each follows the established
discipline: PM-written scope doc -> Sonnet-implemented
body -> fresh-eyes chunk-boundary review ->
followups-in-same-commit -> Status flipped to ready.

## Up next

- **Phase 7 implementation** when go-ahead arrives:
  rizer-code-server-model body, then rizer-hcr-safety
  body. After both ship, a phase-7 cumulative review
  catches seams (per the discipline that paid off in
  phase 6 and phase-6.5).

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
  performance budgets and Criterion benchmarks deferred.
  Pattern is consistent across most crates. ADR not yet
  earned -- a future crate that breaks the pattern (must
  measure at first release because a consumer's latency
  budget forces it) is the contrast point that earns the
  ADR.

Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.

## Recent discoveries

(empty)
