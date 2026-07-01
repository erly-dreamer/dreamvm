# Parked perf branches -- landed work not yet in `main`

`main` is the authoritative record of current implementation state, but the
branch-retention policy (see `README.md`) keeps landed perf work on
`perf/<lever>` branches until it merges. That creates a gap: work can be real,
committed, and tested on a branch while `main`'s prose still calls it unstarted.

This ledger closes the gap. It is the `main`-side index of every unmerged perf
branch: what has LANDED there, its current state, and why it has not merged. The
DETAILED docs stay on the branch (this is a pointer, not a copy -- do not
duplicate the analysis here, or the two diverge). Refresh a row when a branch
parks (ends a session with landed-but-unmerged work that is not an obvious
fast-follow merge); a branch that merges this session does not need a row -- drop
it from this file instead.

State legend: **ACTIVE** (in progress) | **PARKED** (stalled or blocked on a
larger effort).

## Still unmerged

- **`perf/jit-tier2-core` (Tier-2 fixnum specialization) -- PARKED at the
  FOUNDATION (2026-07-01, on origin).** The next JIT dispatch lever: replace the
  per-op `shim_bif2` dispatch (S3d's remaining wall) with an inline fixnum-guarded
  native `iadd`/`isub` over the tagged `Term`. Landed so far (behavior-neutral,
  compiles + clippy-clean default AND unsafe-jit): `JitCompiler` now STORES the
  bif_table (was ignored) + threads it to `compile_one`/`emit_instrs` for
  compile-time `BifTable::int_fast_op` classification; `dreamvm-term` gained a public
  `fixnum` module (the tag scheme, one owner). NOT merged to main -- this is
  foundation, not the lever; the branch holds it until the codegen lands. Remaining
  (scoped + risk-flagged in `experiments/jit-tier2.md` "Increment 1", design
  validated by a Plan-agent pass): the drop-safe store shim, the fixnum
  guard/extract emission, the `GcBif2` Add/Sub fast-path branch, equivalence +
  bignum-deopt + `IntFastOp::eval`-parity tests, and an `arith_jit` count-loop slope
  bench (target: beat the current ~28% S3b shim-based loop). Resume: fresh worktree
  off `origin/perf/jit-tier2-core`.

Both v0.7 HEADLINE structural closers (`perf/decoupled-delivery` / R6 and
`perf/jit-tier2` / the JIT S3 program) MERGED to `main` 2026-07-01 and their branches
were deleted (see "Merged + deleted"); the S3b self-tail-loop increment also merged
(`84cbf6a3`). `perf/jit-tier2-core` above is the ONLY unmerged perf branch.

## Merged + deleted

Both **v0.7 headline structural closers** merged to `main` 2026-07-01 (branches
deleted local + origin -- once merged the content is in `main`'s history, so the
branch is noise):

- **`perf/decoupled-delivery` (R6 -- scheduler scaling).** Steal-on-idle
  migration is now the DEFAULT. The steal-on mnesia wedge (which ADR 0022
  misdiagnosed as a delivery reorder) was two migration-COMPLETENESS bugs -- a
  lost `receive ... after` timer across migration + a migrated-away-pure-home
  delivery loss -- both fixed (regression-tested). Validated green at every layer
  with steal ON: mnesia contended-txn 48/48 at S=2 AND S=4, full `cargo test
  --workspace` 632/0, and the REAL multi-node serving acceptance (cluster 11/11,
  liveview_deep_wire 9/9, channels/liveview_wire) -- the exact serving/Presence
  path the N=CPU-flip regression hid in. The ADR-0022 producer/`InboxDirectory`
  infra ships too (the directory is load-bearing: the delivery-loss reroute
  consults it as the authoritative residency map). Detail:
  `experiments/scheduler-decoupled-delivery.md`.

- **`perf/jit-tier2` (the JIT S3 program).** S3a inter-function inlining (correct,
  a measured null on its own) + a per-thread `execute_jit` scratch-reuse that
  FLIPPED that null past ADR-0009's 20% = the shipped JIT dispatch win. The truer
  measure (budget-bump A/B swept by HEAD SIZE): the JIT is **1.6-3.7x faster than
  interp at REALISTIC head sizes** (M=256 ops = 3.7x); the tiny-head "20% at K>=4"
  badly undersold it (those were drowned in a ~40us call_function process-setup
  floor + trivial leaves). Policy DEBT MARKER (documented, fast-follow): the shipped
  ">=2x -> native-call" rule is runtime-suboptimal -- inline beats native-call ~10%
  at every realistic size (i-cache holds even a 320KB inlined body in a tight loop),
  so the corrected policy is INLINE-when-it-fits + native ONLY as the over-budget/
  recursion code-size safety valve, coupled with a raised default `S3_INLINE_BUDGET`
  (needs its own measurement on a multi-hot-function workload, not the microbench).
  Plus the check-layers fix
  (leaf-JIT factory wired at the `dreamvm-cli` composition root, not the `dreamvm`
  L7 crate). S3d (native JIT->JIT call) built + correct but a measured NULL --
  root cause: a ~40us `call_function` process-setup floor confounded the seam
  attribution; scratch-reuse already banked the removable seam cost; the residual
  wall is Tier-1 SHIM execution, which S3d cannot touch. S3d is kept (gated behind
  `unsafe-jit`, the native-call foundation for the recursion class). `unsafe-jit`
  is now in CI (ADR 0009 s5, the >=20% evidence met). Next lever: Tier-2. Detail:
  `experiments/jit-tier2.md` + `-jit-s3-inter-function-inlining.md`.

Five earlier efficiency levers (`ets-keyed-select`, `term-alloc-meter`,
`binary-match-onecopy`, `ets-info-size`, `instruction-shrink`) also landed in
`main` 2026-07-01 with their branches deleted. The norm: **delete a perf branch
once it merges** (the retention policy is about keeping PARKED / rejected
experiments, not merged ones).
