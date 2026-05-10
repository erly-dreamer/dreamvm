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

**rizer-app-runtime v0.1 (third phase-9.5 runtime-only-query
crate).** Typed live wrapper over `application:which_applications/0`,
`application:get_all_env/1`, `application:get_all_key/1`,
`application:get_application/1`, and `application:get_key/2`.
Two consumer profiles pull hardest:

- The cluster explorer wants a one-stop typed view of which
  applications are running on a peer node and at what
  versions, plus per-app environment so deploy diffs can
  highlight config drift.
- A pre-deploy probe that wants to confirm an application
  named in a release is loaded on a target before triggering
  HCR: `application:get_key(App, vsn)` on the live node
  paired with the release's expected `vsn` from
  `rizer-release`.

Borrow the typed shape from `rizer-cluster::app` (existing
prior art covers `which_applications`, `get_all_env`,
`get_all_key`). Composes rizer-rpc plus rizer-erldist-blocking;
follow the rizer-system-info / rizer-process-info template
(Adapter trait, `connect` / `peer` / `close` lifecycle,
closed key / value enums where applicable, per-error-variant
unit tests, real-OTP integration test via `rizer-otp-harness`).

Recently shipped:

- rizer-system-info v0.1 (Layer 5 typed wrapper over
  `erlang:system_info/1`, `erlang:system_flag/2`,
  `erlang:statistics/1`, `erlang:memory/0,1`, and
  `erlang:nodes/0,1,2`; second runtime-only-query phase-9.5
  crate). Composes rizer-rpc + rizer-erldist-blocking.
  `SystemInfoLive` connection type with `system_info` /
  `system_info_many` / `statistics` / `memory` / `memory_one`
  / `nodes` / `nodes_filtered` / `nodes_with_info` /
  `system_flag` / `schedulers_online`. Closed key enums
  (~38 SystemInfoKey variants, ~18 StatisticsKey, 9
  MemoryType, 5 NodeFilter, 8 SystemFlag) per the
  scope doc; `Custom(Atom)` escape hatch deferred. Typed
  value enums (`SystemInfoValue`, `StatisticsValue`,
  `SystemFlagPrevious`) and result structs (`SystemInfo`,
  `MemorySnapshot`, `NodeInfo`, `SchedulerWallTime`).
  Per-error-variant unit tests; mock-adapter lifecycle
  test; 91 decoder tests; real-OTP integration test
  exercises every public method against mise-pinned OTP 28.
  Chunk-boundary review caught two BLOCKERs (nodes/2
  InfoOpts encoded as proplist instead of map per spec
  line 11630; connection_id BigInt arm missing for
  values > i32::MAX since ERTS uses Uint32) and several
  MAJORs/MINORs (missing nodes_with_info decoder tests,
  realotp not exercising nodes_with_info, ErrorKey::Nodes
  copy-paste in memory parser, duplicate decode-recovery
  test). All fixed; flag `scheduler_wall_time` reply-shape
  divergence (gen_server trap returns 2-tuple instead of
  documented `boolean()`) recorded as Open question 3 with
  realotp swapped to `BacktraceDepth` (a direct flag).
  No separate oracle file per ADR 0016. Borrowed type
  shapes from `rizer-cluster::system` (8 verbs prior art);
  cluster's module stays as-is for now -- consolidation
  tracked as Open question 1.

- rizer-otp-harness v0.1 (test-only crate; not in the
  layer map). Consolidates EpmdGuard / OtpNodeGuard /
  free_port / epmd_available / erl_available / OtpFixture +
  OtpNodeSpec helpers across the phase-9.5 realotp
  suites. Drop order is load-bearing (`_node` before
  `_epmd`). xtask exclusion set used to keep the crate
  out of the layer map.

- rizer-process-info v0.1 (Layer 5 typed wrapper over
  `erlang:process_info/1,2` and `erlang:processes/0`; first
  runtime-only-query phase-9.5 crate). Closed `Item` enum
  covering all 41 entries from `pi_args[]`
  (`erl_bif_info.c:813-855`) including `{dictionary, Key}`.
  Typed `ProcessInfo` struct of `Option<TypedShape>` fields;
  StackFrame distinct from MfaLocation per
  `erlang.erl::stack_item/0` lines 8440-8445 (third element
  may be arity OR captured arglist); MonitorTarget PortName
  variant per `erlang.erl:8420-8422` shared inner union.
  Real-OTP integration against mise-pinned OTP 28. Review
  caught one BLOCKER (stack_item arglist silent-fail) and
  one MAJOR (port-by-name monitor drop); both fixed.

Older entries pruned (rizer-msacc-live / rizer-instrument-live
/ rizer-trace-live phase-9.5 trigger crates;
rizer-app-resource Vsn widening; rizer-instrument / rizer-msacc
/ rizer-cover Layer 3 readers; rizer-crashdump-resolver /
-diff Layer 4 view-crates; ADR 0013 MD5 retrofits) -- see
`git log` for detail.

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
- Phase 9.5 live family: rizer-trace-live, rizer-instrument-live,
  rizer-msacc-live, rizer-process-info, and rizer-system-info
  v0.1 shipped. Remaining: rizer-{c,e,f}prof-live (start / stop
  / collect lifecycle over the static parser, requires
  Rust-side Drop cleanup), runtime-only queries (rizer-pg,
  rizer-global, rizer-net-kernel, rizer-supervisor,
  rizer-persistent-term -- rizer-app-runtime is the *Now*
  pick), rizer-crashdump-trigger (live trigger + capture,
  pairs with the resolver).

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
- **Mock-adapter boilerplate consolidation.** Five phase-9.5
  crates (rizer-process-info, rizer-system-info, rizer-trace-live,
  rizer-instrument-live, rizer-msacc-live) each duplicate a
  `RecordingAdapter` / `extract_alias` / `build_live_with_replies`
  helper across two-to-three test files (~270 lines per crate).
  The shape is mechanical -- record sent envelopes, return canned
  replies, drive the alias-reply tag from each `RegSend`. Earns
  its place as a `MockAdapter` module on `rizer-otp-harness`
  (gated behind a `mock` feature so production realotp tests
  do not pull it). Trigger to act: a sixth phase-9.5 crate.
- **Cluster consolidation after rizer-app-runtime.** Per
  `rizer-process-info` and `rizer-system-info` Open Q1
  (revised 2026-05-10): defer the cluster::process /
  cluster::system delegation refactor until
  `rizer-app-runtime` lands, then consolidate all three
  pairs (cluster::{process, system, app} delegating to
  the live-wrapper crates) in one focused refactor with a
  single canonical-shape decision. `rizer-explorer` is on
  the migration path. Layer rule already permits the moves
  (cluster is layer 6).
- **OTP-version assertions in realotp tests.** Both
  rizer-process-info and rizer-system-info hardcode
  `s.starts_with("28")` against `system_info(otp_release)`.
  Will break on `mise.toml` toolchain bump. Not blocking; the
  realotp suite is bumped intentionally with the toolchain
  pin. Worth a shared `expected_otp_release()` helper in
  rizer-otp-harness if a third copy lands.

Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.

## Recent discoveries

(empty)
