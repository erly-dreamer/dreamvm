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

**rizer-crashdump consumer-driven expansion landed.** Driven by
`~/projects/rizer-tools/`'s wishlist; replaces the
`lila/upstream-reqs` branch with properly-disciplined commits.
Six chunks shipped:

1. ~~ADR 0014 serde adoption policy~~ (`e94d773`).
2. ~~SectionRef borrowed + Copy, Taints field~~ (`4043b29`).
3. ~~Typed projections: scheduler, allocator, timer,
   proc_stack, fun + extra ProcessEntry/EtsTableEntry
   fields~~ (`28251f5`).
4. ~~Term decoder + section parsers (proc_heap,
   proc_messages, proc_dictionary, persistent_terms,
   literals, binary)~~ (`c355eb7`).
5. ~~Lazy term-section decode + atom-search hints~~
   (`2834001`).
6. ~~Optional serde feature on rizer-symbols and
   rizer-crashdump per ADR 0014~~ (`9aca8a4`).

Remaining work:

1. **Update rizer-tools** to consume the new APIs. The
   redesign is API-compatible enough that
   `rizer-crashdump-engine`'s `convert_shallow` shape
   already matches (term-section fields default empty;
   lazy methods populate). Verify build / tests green
   against new rizer-crashdump. Once green, delete
   the `lila/upstream-reqs` branch from origin and clear
   the resolved entries from
   `docs/design/upstream-wishlist.md` (CRASH-001 through
   CRASH-011 are all addressed; SYM-001 / SYM-002 remain
   open and stay in the wishlist).

2. **MD5 retrofit per ADR 0013 -- rizer-dets v9(c) header
   MD5 verification** (deferred-work-completion). Reference:
   `~/github/erlang/otp/lib/stdlib/src/dets_v9.erl` --
   find the `header_md5` / `md5_check` paths and the byte
   span the digest covers. Add `md-5 = { workspace = true }`
   to the dets crate, surface `verify_header_md5` (or
   similar shape per the format), update scope-doc
   Deferred entry, add unit tests.

3. **MD5 retrofit per ADR 0013 -- rizer-beam-format module
   checksum** (candidate, lower priority). The BEAM
   module's `Attr` chunk records an MD5 attribute (`vsn`)
   that OTP uses for module-version identity.
   `compile.erl` computes the digest over the forms list;
   verification lands as a sibling `verify_module_md5`
   method or a free function. Lower priority than dets
   because no deferring open question -- this is
   toolbox-enrichment, not deferred-work-completion.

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
- Crashdump tier (Phase 7.5): rizer-crashdump-resolver
  (cross-process heap address resolution; promotes the
  HeapResolver from `rizer-crashdump-inspector`'s engine),
  rizer-crashdump-diff (compare two CrashDump values --
  process / memory / ETS deltas; mirrors rizer-beam-diff).
- Phase 9.5 live family: redbug-style live tracing
  (rizer-trace-live), live profiler triggers
  (rizer-{c,e,f}prof-live, rizer-msacc-live,
  rizer-instrument-live), runtime-only queries
  (rizer-process-info, rizer-system-info, rizer-pg,
  rizer-global, rizer-net-kernel, rizer-supervisor,
  rizer-app-runtime, rizer-persistent-term),
  rizer-crashdump-trigger (live trigger + capture, pairs
  with the resolver).

**Cleanup sweep:** existing scope docs use "deferred until
a consumer surfaces" language for live / control adapters
that are now `candidate` under the toolbox philosophy
(rizer-cprof-control, rizer-eprof-control,
rizer-fprof-trace, etc). Reclassify and cross-reference
phase 9.5 entries.

**Serde adoption follow-ons** (per ADR 0014). The
crashdump expansion landed `serde` features on
rizer-symbols and rizer-crashdump. Cross-crate audit
(2026-05-10) found these crates as natural next
candidates *when a consumer surfaces*: rizer-erl-ast
(AST -> JSON for tools / lsp output), rizer-trace-events
(trace event JSON), rizer-spec (type spec JSON),
rizer-fprof (profile JSON), rizer-beam-format
(parsed BEAM JSON), rizer-disk-log / rizer-dets /
rizer-ets-snapshot (parsed-file JSON). Each follows the
same pattern: optional feature, validating constructors
on deserialize. None ships speculatively -- the trigger
is a non-test consumer that needs serialize/deserialize.

**Cross-crate audit notes (2026-05-10).** Beyond serde,
the crashdump-specific patterns mostly do not apply
broadly: format-reader crates already lazy-iterate
(rizer-disk-log, rizer-fprof, rizer-trace-events),
identity types are already `Arc<str>`-backed, and byte
offsets / line-column info are already preserved where
relevant (rizer-source ByteRange, rizer-erl-ast Anno,
rizer-disk-log payload offsets). The lazy-on-demand-by-id
shape in rizer-crashdump (`cd.parse_proc_heap(pid)`) is
unique to that domain; it is not a missing feature
elsewhere. The atom-search bloom-filter hint is similarly
specific. No retrofit is queued from this audit.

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
- ~~**MD5-deferral / hash-crate ADR.**~~ Resolved by ADR 0013.
  Workspace consensus: `md-5 = "0.10"` for MD5, `sha1` /
  `sha2` from RustCrypto when SHA surfaces, `blake3` for
  internal caching, `ring` declined. Retrofit chunk in
  *Now* above.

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
