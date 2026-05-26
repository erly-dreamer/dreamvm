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

**B1 + B3 in parallel.** A-tier foundation is complete (A1-A6 + the
v0.2 workspace coordination commit + ADR 0009 codifying the safe-by-
default discipline). The two B-chunks with satisfied dependencies run
in parallel:

- **B1**: `dreamvm-process` -- depends on A4 (mailbox), A5 (resources),
  A6 (gc). All shipped.
- **B3**: `dreamvm-bif-erlang` rewrite onto `#[bif]` -- depends on A3
  (bif-macro). Shipped. Includes adding the runtime hooks A3's
  generated code expects (`set_exception`, `charge_reductions`,
  `Term::NON_VALUE`, `Atom::from_static("rust_panic")`).

B2 (`dreamvm-sched`) waits for B1 to land (needs the process
lifecycle to schedule).

## Last completed

**A6: `dreamvm-gc` generational copying** (2026-05-26). Per-process
young+old heap, minor/major collection via flat `Term::eq` liveness
against roots (sound under the v0.2 owned-`Term` model), stop-the-
world, `ResourceDropHook` for explicit-close cooperation with A5's
`Resource<T>`, hibernate routes through the major-GC pipeline so
the drop hook fires consistently. 17 tests; safe Rust per ADR 0009.

A3 (`dreamvm-bif-macro`), A4 (`dreamvm-mailbox`), A5
(`dreamvm-resources`) all shipped in the same parallel burst plus
ADR 0009 (feature-gated unsafe performance paths) and the v0.2
workspace coordination commit. See `git log` for the full sequence.

## Up next

The v0.2 chunk sequence per the milestone plan. Three tiers (A:
foundation, B: mid-stack, C: cross-cutting + release) following
the bootstrap doc's pattern from v0.1. A-tier complete; B-tier
in flight.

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

- **Entry-fn naming inconsistency** in `crates/xtask/src/`: `fixtures::cmd_gen_fixtures` keeps the `cmd_` prefix; `oracle::gen_bif_oracle` / `oracle::gen_interp_oracle` drop it. Pick one when next touching xtask.
- **Cross-borrow of toolchain helpers**: `fixtures.rs` reaches into `oracle::mod`'s `workspace_root` / `mise_available` / `read_pinned_otp_version`. Cleaner: peer `toolchain.rs` module hosting the shared helpers.
- **`gen-interp-oracle`'s dead precondition**: `fixtures_dir.exists()` check at `crates/xtask/src/oracle/interp.rs` is misleading -- the spot-check uses an inline anonymous fun, not `factorial.beam`. Either drop the precondition or rewrite the spot-check to actually load the fixture.
- **`oracle/bif.rs` and `oracle/interp.rs` near-duplicates**: shared `spot_check(label, expr, expected, regen_path)` helper would collapse each to ~15 lines. Address when C3 adds the next generator.

A5 review surfaced (deferred to C6 release-readiness walk):

- **`dreamvm-resources::Resource::with_value` recovers from a poisoned `Mutex`** and returns `Ok(...)` while `is_closed()` returns `true` after the same poison event. Asymmetric. Likely fix: `with_value` returns `AlreadyClosed` on poison, aligning with `is_closed`. One-liner change with a targeted test.
- **Re-entrant deadlock potential** in `Resource::with_value` if the closure calls back into the same Resource (`std::sync::Mutex` is non-reentrant). v0.2 single-tenant trust model accepts; document explicitly in doc-sweep.
- **Three deferred entries in `dreamvm-resources` scope doc** lean on the disallowed "no internal consumer yet" framing per ADR 0005. Reword before the C6 status flip: each needs a concrete engineering reason about *design ambiguity* the next consumer would force rather than mere consumer-absence.

A6 review surfaced (carried as Open questions in `dreamvm-gc` scope doc):

- **`F_NEED_FULLSWEEP` parity gap**: BEAM forces full sweeps on allocation pressure via a `need` arg; DREAM's `gc_minor` has no equivalent. B2 scheduler integration may need a `gc_with_need(roots, hook, need: usize) -> GcStats` API.
- **Old-gen pre-allocation** (`2 * INITIAL_HEAP_SIZE` per process) may not pay at 100k processes. C4 benchmark on real workloads will give data.
- **`gc_major_inner` returns `Duration::ZERO`**: footgun if anyone calls inner directly. Cosmetic; rename to `_no_timing` or return `Option<Duration>` next time the file is touched.

## Open questions

- **erly-concurrency Wave 2 landing date.** DREAM v0.3 cannot
  start until `erly-erldist-tokio`, `erly-rpc-tokio`,
  `erly-epmd-tokio` ship at erly. v0.2 is insulated; confirm
  timing before v0.3 work begins. Per the bootstrap doc's
  "Working on erly directly" section, if those waves haven't
  landed when v0.3 starts, the agent picks up the erly side
  themselves.
