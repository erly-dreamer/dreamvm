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

(empty -- pull next item from *Up next* when work begins)

Recently shipped:

- rizer-app-resource `vsn` typing widened from
  `Option<String>` to a typed `Vsn` enum
  (`Literal | Vcs | Cmd | File | VcsTagged`) so rebar3
  ecosystem `.app.src` files parse cleanly. Mix-style
  fixtures continue to work via `Vsn::Literal`; rebar3
  directives (`{cmd, _}`, `{file, _}`, `{git, short|long}`,
  bare VCS atoms per `rebar_utils:vcs_vsn_cmd/3`) now decode
  to typed variants. Pre-1.0 breaking-change extension per
  ADR 0007; pairs with declining rizer-app-src as a separate
  crate (the gap that would have justified it). Synthetic
  `rebar3_style.app.src` fixture committed; 5 new unit tests
  for the directive shapes; proptest extended over the new
  `Vsn` variants.

- rizer-instrument v0.1 (`instrument:allocations/0,1` and
  `instrument:carriers/0,1` ETF reader). Layer 3; depends on
  rizer-etf and rizer-symbols. Two parser entry points
  (allocations vs carriers); `NotEnabled` surfaced as a typed
  error for the documented `{error, not_enabled}` path.
  `AllocationOrigin` four-arm union (atom / mfa / pid / port)
  covering all `flags` combinations from `instrument.erl:172`.
  Open-set Atom for block_type and allocator_type per the
  `erl_alloc.types` reality. Three real fixtures captured under
  `+Muatags true` against the mise-pinned OTP 28; ADR 0008
  oracle is drift-tolerant: histogram dimensions exact,
  histogram-width uniformity asserted across every tuple,
  block-type / allocator-type atom sets exact, counts compared
  as lower bound (NIF lazy-load + carrier churn drift them),
  `unscanned_seen` boolean rather than absolute bytes. 29 unit
  tests + oracle. Status: ready.

- rizer-msacc v0.1 (`erlang:statistics(microstate_accounting)`
  / `msacc:stats/0,2` ETF reader). Layer 3; depends on rizer-etf
  and rizer-symbols. Two-form acceptance (`msacc_data` raw +
  `msacc_stats` percentages) on the `'$type'` map key; rejects
  the lower-level BIF's unwrapped form (canonical input is
  through `msacc:stats/0,2`). Forward-compat: unknown state
  atoms preserved as `MsaccState::Unknown(Atom)`; unknown
  thread types rejected as InvalidShape (closed enum, 6
  categories stable for years). ADR 0008 oracle compares
  structural shape (kind, thread_count, type_histogram,
  state_keys) -- counter values drift run-to-run; the unit
  suite covers per-counter parsing with hand-built terms.
  Status: ready.

- `9e490aa` -> `c2204cc` rizer-cover v0.1 (.coverdata
  reader). Layer 3 view-crate; depends on rizer-etf and
  rizer-symbols only. Custom 1-byte-prefix-with-`{'$size',
  N}`-overflow framing carrying compressed `term_to_binary`
  blobs (NOT `disk_log` halt-log; that claim in earlier
  roadmap prose was stale and is now corrected). Two item
  shapes: `{file, Module, FilePath}` and the on-the-wire
  `{{bump, M, F, A, C, L}, Count}`. open/parse/parse_iter
  surface; streaming iterator added beyond the
  rizer-ets-snapshot pattern for large exports. ADR 0008
  differential oracle (oracles/cover/probe.erl is a
  faithful reimplementation of cover.erl::get_term/1) over
  three real fixtures (empty / single-module / multi-module)
  generated against the mise-pinned OTP 28 toolchain. 27
  unit tests + 2 oracle tests, all green; all five gates
  green. Status: ready.

- `4255c77` -> `648b342` rizer-crashdump-resolver v0.1.
  Layer 4 view-crate per ADR 0010; cross-process heap
  address resolution with typed `ResolvedTerm` enum.
- `6a675ac` -> `275782e` rizer-crashdump-diff v0.1.
  Layer 4 view-crate; six-axes structural delta. Phase 7.5
  view-crate cluster complete.
- `8993d57` / `be4a875` ADR 0013 MD5 retrofits across
  rizer-dets (v9(c) header) and rizer-beam-format
  (module_md5 per beam_lib:md5/1).

## Up next

The roadmap at-a-glance table at the bottom of `02-roadmap.md`
is the source of truth for shipped / anticipated / candidate.

**v0.2 follow-ons:** rizer-core-erlang (text parser),
rizer-fprof (aggregator), rizer-xref (functions-mode).

**Anticipated:** rizer-types (the BDD lattice), plus the
phase 8 batch -- rizer-behaviours, rizer-edoc, rizer-exdoc,
rizer-elixir-ast, rizer-project-lock.

**Candidates** (well-shaped, deps ready, sequencing open):

- Static format coverage: rizer-beam-disasm (BEAM Code chunk
  -- the largest single gap, multi-week chunk). rizer-cover,
  rizer-msacc, and rizer-instrument shipped at v0.1.
- Phase 9.5 live family: now unblocked -- every static-side
  parser the live family pairs with has shipped (msacc,
  instrument, fprof, eprof, cprof, trace-events) and so have
  rizer-rpc + rizer-erldist-blocking. Natural first crate is
  rizer-trace-live (redbug-style tracing -- highest tool-builder
  demand). After that: rizer-{c,e,f}prof-live, rizer-msacc-live,
  rizer-instrument-live (each a thin trigger-and-collect over
  the static parser), runtime-only queries (rizer-process-info,
  rizer-system-info, rizer-pg, rizer-global, rizer-net-kernel,
  rizer-supervisor, rizer-app-runtime, rizer-persistent-term),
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
