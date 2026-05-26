# DREAM plan

The rolling-resolution plan. Forward-looking. Detail decreases with
distance from *Now*.

See `loop.md` for how to update this file. Per ADR 0005, per-crate
detail lives in `docs/crates/<name>.md`; this doc names work units
and points at the canonical detail rather than duplicating it.

## Update protocol

- *Now* holds the in-progress chunk plus its DoD. One chunk at a
  time per loop.md's single-stream rule.
- *Last completed* is capped at one item and overwritten on each
  chunk completion. Git log is the canonical history.
- A chunk is the DoD-reaching unit (the cohesive buildout commit
  per loop.md), not the commit count.
- *Recent discoveries* gets distilled and emptied at each loop
  step.
- *Eventually* points at the roadmap; do not duplicate the
  roadmap here.

## Now

**A3 review + workspace coordination bundle**: A3 (`dreamvm-bif-macro`
implementation) completed; fresh-eyes opus review is in flight. Once
that lands, the orchestrator commits A3's source + the stub agent's
5 new crate skeletons (`dreamvm-mailbox`, `dreamvm-resources`,
`dreamvm-gc`, `dreamvm-process`, `dreamvm-sched`) + the workspace
`Cargo.toml` member registration + xtask `layer_map` entries as a
single coordinated commit. The skeletons unblock A4/A5/A6 to run
fully parallel (no workspace contention).

## Last completed

**A1: `dreamvm-interp` substrate reshape** (2026-05-26).
Introduced `SchedulingPolicy`, `CostModel`, `YieldStrategy`,
`GcStrategy` traits; `LatencyPolicy` with BEAM-default values
(`SLOT_BUDGET = 4000`); `ProcessImpl<P>` generic with `PhantomData<P>`;
`type Process = ProcessImpl<LatencyPolicy>` alias; `Dispatcher<P>`;
`call_function_with_policy::<P>` generic entry; `dispatch_loop::<P>`
hot path with policy-parameterized cost and yield-check sites.
All 43 unit tests + 10 oracle entries green; downstream crates
build unchanged; layer check clean.

A2 (`xtask` layout split) shipped in the same parallel burst; see
`git log` for both commits.

## Up next

The v0.2 chunk sequence per the milestone plan. Three tiers (A:
foundation, B: mid-stack, C: cross-cutting + release) following
the bootstrap doc's pattern from v0.1.

- **A3**: `dreamvm-bif-macro` -- proc-macro for the `#[bif]`
  attribute. Generates per-pool monomorphized wrappers with
  reduction accounting, panic isolation, and exception conversion.
  Standalone (no v0.2 dreamvm-* deps). Per ADR 0003.
- **A4**: `dreamvm-mailbox` -- untyped FIFO mailbox with BEAM-
  equivalent selective receive. Typed and hybrid shapes deferred
  to v0.3+.
- **A5**: `dreamvm-resources` -- `Resource<T>` wrappers, explicit-
  close BIF pattern, Drop coordination with GC.
- **A6**: `dreamvm-gc` -- generational copying, stop-the-world,
  per-process. BEAM-default algorithm; per-pool variation v0.4+.
- **B1**: `dreamvm-process` -- spawn / link / monitor / exit /
  hibernate lifecycle. PID identity wraps `erly_symbols::Pid` per
  ADR 0004.
- **B2**: `dreamvm-sched` -- single `Pool<LatencyPolicy>` and
  top-level `Scheduler` coordinator. Multi-pool infrastructure
  ready; only one concrete pool ships at v0.2. Core scheduler
  stays sans-io per ADR 0002.
- **B3**: `dreamvm-bif-erlang` rewrite onto `#[bif]`. Mechanical
  rewrite of the v0.1 hand-written BIFs plus the v0.2 process
  BIFs (`spawn/1,3`, `send/2,3`, `link/1`, `monitor/2,3`,
  `demonitor/1,2`, `self/0`, `exit/1,2`, `process_flag/2`).
- **C1**: `dreamvm` + `dreamvm-cli` integration; ship the
  `ring.beam` fixture and v0.2 headline command
  (`dreamvm-cli run ring.beam ring:run/2 <N> <K>` printing the
  final ring count, matching C BEAM bit-for-bit).
- **C2**: term-notation parser extension in
  `dreamvm-test-harness` -- extend the `OracleEntry` parser to
  handle atoms, lists, tuples, and pid/ref placeholders. Lands
  before C3.
- **C3**: differential oracle coverage pass for v0.2 BEAM-
  observable crates per ADR 0008.
- **C4**: criterion benchmark harness -- one-time infrastructure;
  baseline measurements for interp dispatch, BIF dispatch, mailbox
  scan, GC pause distribution, spawn throughput. Sets perf
  baselines for v0.3+; does not gate v0.2.
- **C5**: smoke-test discipline pass (2 personas) -- day-1 v0.3
  OTP-behaviour implementor + GC-stress evaluator.
- **C6**: release-readiness walks per ADR 0005 -- per-crate 7-item
  checklist; flip `Status: ready` where the walk clears; update
  the at-a-glance table in `docs/design/02-roadmap.md`.
- **C7**: tag `v0.2.0` -- workspace version bump, CHANGELOG entry,
  README refresh, reflection + memory capture, tag.

## Soon

Beyond v0.2, see the roadmap. v0.3 cannot begin until
erly-concurrency Wave 2 (`erly-erldist-tokio`, `erly-rpc-tokio`,
`erly-epmd-tokio`) has landed; per the bootstrap doc, if those
waves haven't landed when v0.3 starts, the agent picks up the
erly side themselves.

## Eventually

See `docs/design/02-roadmap.md` for the v0.2-v0.5 milestone arc.
v0.3 begins distribution + OTP behaviours. v0.4 lands the
Cranelift JIT. v0.5 ships the Phoenix LiveView clustered
acceptance test.

## Recent discoveries

xtask polish items deferred from A2 review (READY verdict; non-blocking):

- **Entry-fn naming inconsistency** in `crates/xtask/src/`: `fixtures::cmd_gen_fixtures` keeps the `cmd_` prefix; `oracle::gen_bif_oracle` / `oracle::gen_interp_oracle` drop it. Pick one when next touching xtask. Most visible at the dispatch table in `main.rs`.
- **Cross-borrow of toolchain helpers**: `fixtures.rs` reaches into `oracle::mod`'s `workspace_root` / `mise_available` / `read_pinned_otp_version`. Sibling-into-sibling-submodule is structurally odd. Cleaner: peer `toolchain.rs` module hosting the shared helpers.
- **`gen-interp-oracle`'s dead precondition**: `fixtures_dir.exists()` check at `crates/xtask/src/oracle/interp.rs` is misleading -- the spot-check uses an inline anonymous fun (`fun fact/1`), not `factorial.beam`. Either drop the precondition or rewrite the spot-check to actually load the fixture (which would make the gate meaningful per test-discipline).
- **`oracle/bif.rs` and `oracle/interp.rs` near-duplicates**: both ~70 lines following the same skeleton (mise-check -> workspace_root -> read OTP version -> spawn erl -noshell with inline expr -> compare). A shared `spot_check(label, expr, expected, regen_path)` helper would collapse each to ~15 lines and make adding a new oracle obvious. Address when v0.2's C3 oracle-coverage chunk adds the next generator.

## Open questions

- **erly-concurrency Wave 2 landing date.** DREAM v0.3 cannot
  start until `erly-erldist-tokio`, `erly-rpc-tokio`,
  `erly-epmd-tokio` ship at erly. v0.2 is insulated; confirm
  timing before v0.3 work begins. Per the bootstrap doc's
  "Working on erly directly" section, if those waves haven't
  landed when v0.3 starts, the agent picks up the erly side
  themselves.
