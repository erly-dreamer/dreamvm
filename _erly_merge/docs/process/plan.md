# rizer plan

The rolling-resolution plan. Detail decreases with distance from
*Now*. Past items are pruned; the doc is forward-looking.

Target: <=250 lines. Far-term sections stay short by design --
detail in *Eventually* is a smell. The budget guards against
dumping-ground use; losing genuinely useful detail to make a
number is the wrong trade.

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

**rizer-system-info v0.1 (next phase-9.5 runtime-only-query
crate).** Typed live wrapper over `erlang:system_info/1`,
`erlang:system_flag/2`, `erlang:statistics/1`, and the
adjacent VM-wide BIFs (`erlang:memory/0,1`, `erlang:nodes/0,1`,
`erlang:schedulers_online/0`). Two consumer profiles pull
hardest:

- The cluster explorer wants a one-stop typed snapshot of
  scheduler-online count, memory breakdown, and
  run-queue / context-switch counters so the dashboard
  does not assemble these by hand.
- `rizer-process-info`'s *Open question 2* names this crate
  as the prerequisite for per-item peer-OTP gating
  (querying `otp_release` on connect cheaply tells the
  caller which `process_info` items will surface `badarg`).

Borrow the typed shape from `rizer-cluster::system` (eight
verbs already in production: `system_info_one`, `memory`,
`statistics`, `schedulers_online`, `nodes`, plus the
`SystemInfoKey` / `SystemInfoValue` / `StatisticsKey` /
`StatisticsValue` enums). Composes rizer-rpc plus
rizer-erldist-blocking exactly like rizer-process-info;
follow that crate's template (Adapter trait, `connect` /
`peer` / `close` lifecycle, per-error-variant unit tests,
real-OTP integration test using the fresh
`rizer-otp-harness`).

Recently shipped:

- rizer-otp-harness v0.1 (test-only crate; not in the
  layer map). Consolidates EpmdGuard / OtpNodeGuard /
  free_port / epmd_available / erl_available / OtpFixture +
  OtpNodeSpec helpers across the five phase-9.5 realotp
  suites (rizer-cluster, rizer-trace-live,
  rizer-instrument-live, rizer-msacc-live,
  rizer-process-info). Fixed `thread::sleep(800ms)`
  replaced by `rizer_epmd_blocking::port_please` polled
  every 50ms with a 5s default budget; the obsolete 200ms
  post-spawn epmd sleep was caught and dropped during
  fresh-eyes review. Drop order is load-bearing
  (`_node` before `_epmd`). Net diff: +87 lines / -821
  lines across the five consumers; realotp wallclock
  shaved by ~500-700ms per suite on the fast path. xtask
  exclusion set used to keep the crate out of the layer
  map (open question records the cleaner dev-dep-kind
  filter as deferred until a second test-only crate
  surfaces).

- rizer-process-info v0.1 (Layer 5 typed wrapper over
  `erlang:process_info/1,2` and `erlang:processes/0`; first
  runtime-only-query phase-9.5 crate). Composes rizer-rpc +
  rizer-erldist-blocking. `ProcessInfoLive` connection type
  with `info` / `info_items` / `list_processes`; closed `Item`
  enum covering all 41 entries from `pi_args[]`
  (`erl_bif_info.c:813-855`) including the `{dictionary, Key}`
  tuple-form. Typed `ProcessInfo` struct of `Option<TypedShape>`
  fields with typed sub-shapes for ProcessStatus,
  ProcessPriority, MessageQueueData, Mfa / MfaLocation,
  StackFrame (distinct from MfaLocation -- per
  `erlang.erl::stack_item/0` lines 8440-8445 the third element
  may be arity OR captured arglist), LinkTarget, MonitorTarget
  (with PortName variant per `erlang.erl:8420-8422` shared inner
  union), GarbageCollection, MaxHeapSize, BinaryRef, LastCalls,
  Suspending. Per-item decoder dispatch by atom name (unknown
  atoms ignored for forward-compat). 12 + 105 + 47 + 3 + 15 + 1
  unit / decoding / encoding / lifecycle / reply-unwrapping /
  doctest tests; 1 real-OTP integration test against mise-pinned
  OTP 28 (51 pids enumerated, status / priority /
  message_queue_len / memory / reductions / label decoded;
  dead-pid -> `Ok(None)`). No separate oracle file per ADR 0016.
  Chunk-boundary review caught one BLOCKER (stack_item arglist
  form silently failed to decode) and one MAJOR (port-by-name
  monitors silently dropped). Both fixed; M2/M3/NIT folded in.
  Borrowed type shapes and per-item parsers from
  `rizer-cluster::process` (existing 23-item prior art);
  cluster's module stays as-is for now -- consolidation tracked
  as an open question in the scope doc.

- rizer-msacc-live v0.1 (Layer 5 windowed-sample analogue over
  msacc BIFs; `sample(duration)` delegates to OTP's self-cleaning
  `msacc:start(Tmo)`. Window-timeout arithmetic baked into the
  per-call deadline so long windows do not trip the default
  envelope. Standalone `start`/`stop`/`reset` deferred -- they
  flip a global system flag without per-instance ownership.
  Review caught a sub-ms truncation BLOCKER in `duration_to_ms`).

- rizer-instrument-live v0.1 (Layer 5 trigger-and-collect
  template wrapping `instrument:allocations/0,1` and
  `:carriers/0,1`; sets the pre-check + pass-through-to-static-
  parser pattern subsequent live crates follow).
- rizer-trace-live v0.1 (Layer 5 live tracer wrapping `dbg` with
  redbug-style guardrails; review caught the dbg shorthand-atom
  expansion trap per `dbg.erl:2790-2811`).

Older entries pruned (rizer-app-resource Vsn widening,
rizer-instrument / rizer-msacc / rizer-cover Layer 3 readers,
rizer-crashdump-resolver / -diff Layer 4 view-crates,
ADR 0013 MD5 retrofits) -- see `git log` for detail.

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
- Phase 9.5 live family: rizer-trace-live v0.1 (bedrock
  primitive), rizer-instrument-live v0.1 (trigger-and-
  collect template), rizer-msacc-live v0.1 (windowed
  sample analogue), and rizer-process-info v0.1 (first
  runtime-only-query crate, sets the template for the
  remaining queries) shipped. Remaining:
  rizer-{c,e,f}prof-live (start / stop / collect lifecycle
  over the static parser, requires Rust-side Drop cleanup),
  runtime-only queries (rizer-system-info, rizer-pg,
  rizer-global, rizer-net-kernel, rizer-supervisor,
  rizer-app-runtime, rizer-persistent-term),
  rizer-crashdump-trigger (live trigger + capture, pairs
  with the resolver).

**Multi-OTP fixture infrastructure** -- design and plumbing
landed in `docs/stewardship/multi-otp-fixtures.md` plus the
`oracle::shared::mise_exec` / `otp_release_for` xtask
helpers. Per-crate rollouts (rizer-trace-events /
rizer-beam-format / rizer-crashdump pre-OTP-26 fixtures,
rizer-crashdump-diff cross-OTP-version diff) are opt-in via
the documented `--otp <vsn>` pattern; each crate adopts the
layout under its `tests/fixtures/multi-otp/otp-<major>/`
subdirectory when the deferred entry's consumer surfaces.
The CI lane earns its place when the second crate adopts
multi-OTP fixtures (single-crate regen runs locally).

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
- **rizer-spec-diff per-position consumer-facing data.** The
  internal classification compares per-position to produce
  the `ParameterNarrowed` verdict, but the consumer-facing
  variant is per-function. Per-position exposure lands when
  `rizer-types` provides typed-lattice support. Details in
  `docs/crates/rizer-spec-diff.md` Deferred section.
- ~~**Real-OTP test-fixture readiness helper.**~~ Resolved
  by `rizer-otp-harness` v0.1.

Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.

## Recent discoveries

(empty)
