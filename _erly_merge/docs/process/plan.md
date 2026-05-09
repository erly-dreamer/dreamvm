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

`from_source_bytes` sweep across rizer-appup, rizer-relup,
rizer-release. Each gains a `from_source_bytes(&[u8]) ->
Result<Self, ...>` entry composing `rizer_erl_term::parse_term`
with the existing `from_term`. Each consumer's scope doc
updates the deferred source-bytes bullet to "shipped" and the
print-then-parse proptest leg lights up where applicable.
Definition of done: each of the three consumer crates exposes
`from_source_bytes`, has a unit test exercising it on a real
fixture's source text, and has its scope-doc deferred bullet
removed (the deferral is no longer accurate).

`rizer-erl-term` v0.1 closed: 138 tests, fresh-eyes review
verdict "ship after small fixes" addressed in the same commit
(OTP-defined `\e` / `\s` / `\d` escapes producing 27 / 32 / 127
per `erl_scan.erl::escape_char/1`; `fun M:F/A` parsing removed
since `Term::Export` is spec-prohibited; tests added for
BadAtomEscape / BadStringEscape / BadCharEscape /
BadFloat variants; spec doc tightened to reference the actual
`rizer_etf::Term` variant names and `AtomTooLong` listed as a
documented error variant).

## Up next

- **Atom-quoting predicate consolidation.** Four crates
  (rizer-erl-ast, rizer-spec, rizer-appup, rizer-erl-term)
  now ship an atom-quoting helper. Extracting to
  rizer-symbols is the natural next step. ADR 0004 territory
  (identity-types-live-once applies to identity-related
  predicates as well).
- **Phase 7 kickoff** -- `rizer-code-server-model` scope doc
  (paused; do not start without explicit go-ahead).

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
  `rizer-erl-term` plus a follow-on sweep adding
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
