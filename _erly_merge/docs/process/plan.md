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

**rizer-cover v0.1** -- read-only `.coverdata` parser. Static-
format counterpart to `rizer-cover-live` (a future phase 9.5
candidate, not yet on the roadmap). Layer 3 sibling of the
`rizer-cprof` / `rizer-fprof` / `rizer-eprof` profiler-format
trio. Format is custom 1-byte-prefix-with-`{'$size',N}`-overflow
framing carrying compressed `term_to_binary` blobs (NOT
`disk_log` halt-log -- corrects a stale claim in roadmap prose).
Two item shapes: `{file, Module, FilePath}` and
`{#bump{module=M, function=F, arity=A, clause=C, line=L}, Count}`.
Definition of done: scope doc bumped to ready, three real
fixtures, `cover:import/1`-driven differential oracle (ADR 0008),
xtask `gen-cover-fixtures` / `gen-cover-oracle` commands, all
five gates green, roadmap prose corrected.

Recently shipped:

- `8993d57` rizer-dets v9(c) header MD5 verification (ADR 0013).
- `be4a875` rizer-beam-format `module_md5` per
  `beam_lib:md5/1` (significant-chunk digest, FunT OldUniq
  zeroing matches `filter_funtab/1`; ADR 0013).
- `09881fe` cleanup sweep -- reclassified
  deferred-until-consumer entries across rizer-ttb,
  rizer-crashdump, rizer-gleam-cache.
- `4255c77` -> `648b342` rizer-crashdump-resolver v0.1
  (scope doc + impl + HashMapNode followup). Layer 4
  view-crate per ADR 0010, borrowed-from-CrashDump shape,
  typed `ResolvedTerm` enum with Cycle / Unresolved /
  DepthCut / HashMapNode markers, fixes the inspector's
  shared-pointer-collapses-to-cycle bug via per-call
  visited set with post-order pop. Status: ready.
- `6a675ac` -> `275782e` rizer-crashdump-diff v0.1
  (scope doc + impl + memory-semantics doc fix). Layer 4
  view-crate per ADR 0010. Borrowed `&CrashDump<'a>` inputs;
  emits raw deltas (no 10% threshold -- presentation
  policy lives at the consumer); deterministic ordering;
  identity (`diff(x, x)` is empty); reflexivity-of-counts
  under swap. Six axes covered (header, memory, processes,
  modules, spawned-as MFAs, ETS). Status: ready. Phase 7.5
  view-crate cluster now complete.
- `2696ebb` rizer-crashdump docstring tightening
  (EtsTableEntry.memory_bytes calls out the Words*8
  conversion; LoadedModuleEntry.old_code_size spells out
  the OTP "Old size:" hot-code-load semantics).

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
- Crashdump tier (Phase 7.5): both shipped at v0.1.
  rizer-crashdump-resolver (cross-process heap address
  resolution) and rizer-crashdump-diff (two-input
  structural delta). See *Now* recent activity above.
- Phase 9.5 live family: redbug-style live tracing
  (rizer-trace-live), live profiler triggers
  (rizer-{c,e,f}prof-live, rizer-msacc-live,
  rizer-instrument-live), runtime-only queries
  (rizer-process-info, rizer-system-info, rizer-pg,
  rizer-global, rizer-net-kernel, rizer-supervisor,
  rizer-app-runtime, rizer-persistent-term),
  rizer-crashdump-trigger (live trigger + capture, pairs
  with the resolver).

**Multi-OTP fixture infrastructure** (xtask + CI lane).
Shared engineering blocker for several deferred entries:
rizer-trace-events / rizer-beam-format / rizer-crashdump
pre-OTP-26 fixtures, rizer-crashdump-diff cross-OTP-version
diff. Solution shape: `cargo xtask gen-<crate>-fixtures
--otp <vsn>` driving `mise` toolchain switching, plus a
multi-OTP CI lane that runs the fixture-regen probes
against each pinned version. Single piece of infra unlocks
multiple deferred entries simultaneously. Trigger: any one
of the dependent deferred entries surfacing a real consumer
need, or the maintainer deciding the cross-version coverage
is overdue.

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
