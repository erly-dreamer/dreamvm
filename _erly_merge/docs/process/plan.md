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

**Hash-crate ADR + retrofit.** Three crates now defer MD5
verification for the same reason -- `rizer-dets`,
`rizer-disk-log`, `rizer-ets-snapshot`. The "third deferring
crate" trigger named below has fired. `rizer-erldist` already
uses `md-5 = "0.10"` for the dist-handshake challenge
response, so the workspace precedent is set. The chunk:

1. Audit current hash usage across the workspace
   (`rizer-erldist` confirmed; check `rizer-beam-format` for
   BEAM module checksums; check anything else surfacing).
2. Write an ADR (next number after 0012) ratifying `md-5`
   from `RustCrypto/hashes` as the workspace consensus for
   MD5, naming when SHA / blake3 / ring would or would not
   be appropriate, and the policy for how new hash-using
   crates pick.
3. Retrofit MD5 verification into the three deferring
   crates. For each: surface a `verify_md5` method, document
   the digest scope (what bytes are hashed, which items are
   excluded), wire unit tests using known-good fixtures.
4. Update the corresponding scope-doc Deferred entries to
   point at the ADR rather than the open question.

## Up next

The roadmap at-a-glance table at the bottom of `02-roadmap.md`
is the source of truth for shipped / anticipated / candidate.

**v0.2 follow-ons:** rizer-core-erlang (text parser),
rizer-fprof (aggregator), rizer-xref (functions-mode).

**Anticipated:** rizer-types (the BDD lattice), plus the
phase 8 batch -- rizer-behaviours, rizer-edoc, rizer-exdoc,
rizer-elixir-ast, rizer-project-lock.

**Candidates** (well-shaped, deps ready, sequencing open):

- Static format coverage: rizer-cover (.coverdata),
  rizer-app-src (.app.src), rizer-beam-disasm (BEAM Code
  chunk -- the largest single gap, multi-week chunk),
  rizer-msacc, rizer-instrument.
- Phase 9.5 live family: redbug-style live tracing
  (rizer-trace-live), live profiler triggers
  (rizer-{c,e,f}prof-live, rizer-msacc-live,
  rizer-instrument-live), runtime-only queries
  (rizer-process-info, rizer-system-info, rizer-pg,
  rizer-global, rizer-net-kernel, rizer-supervisor,
  rizer-app-runtime, rizer-persistent-term).

**Cleanup sweep:** existing scope docs use "deferred until
a consumer surfaces" language for live / control adapters
that are now `candidate` under the toolbox philosophy
(rizer-cprof-control, rizer-eprof-control,
rizer-fprof-trace, etc). Reclassify and cross-reference
phase 9.5 entries.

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

- **First foundation crate to hit 1.0.** All foundation and
  protocol crates now at v0.1 ready. `rizer-etf` is the
  confirmed leading 1.0 candidate: exercised without surface
  gaps across phases 3, 6, and 7. Trigger is a consumer that
  wants the SemVer / Hyrum's Law contract ADR 0007 names; none
  exists yet. Revisit when one appears.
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
- ~~**MD5-deferral / hash-crate ADR.**~~ Earned and pulled
  into *Now* (above). Three deferring crates trip the
  trigger: `rizer-dets` (v9(c) header MD5), `rizer-disk-log`
  (per-large-entry MD5), `rizer-ets-snapshot` (trailer MD5).
  `rizer-erldist` already uses `md-5 = "0.10"` for the dist
  handshake -- the precedent the ADR ratifies.

- **rizer-spec-diff per-position consumer-facing data.** The
  internal classification compares per-position to produce
  the `ParameterNarrowed` verdict, but the consumer-facing
  variant is per-function. Per-position exposure lands when
  `rizer-types` provides typed-lattice support. Details in
  `docs/crates/rizer-spec-diff.md` Deferred section.

Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.

## Recent discoveries

(empty)
