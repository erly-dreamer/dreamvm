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

- **`lane/yield-state-pooling`** -- PARKED (rejected experiment, kept per
  the retention policy). Thread-local pooling of the typed-recursion
  yield continuation buffers; measured NEGATIVE 2026-07-09 (instructions
  up everywhere; the targeted drop row turned out to be the
  `Arc<[NativeRecursionSite]>` refcount churn, not Vec traffic). Result
  doc on `main`: `runs/yield-state-pooling-2026-07-09.md`. The branch
  holds the working mechanism if a leaner retry is ever wanted; the
  surviving lever is R1b (`docs/process/backlog.md`, scheduler-seam
  program).

Origin also carries two EMPTY experiment pointers whose tips are
ancestors of `main` with no unique commits (the experiments were
reverted in place before committing): `experiment/cont-stack-vars` and
`experiment/fast-yield-loop`. Their negative results are recorded in
`ideal/recursion-rows.md` and the run docs; the pointers hold nothing
and can be deleted at the steward's convenience. The 2026-07-09 lane
branches that MERGED (`lane/jit-cont-frame-fat`,
`lane/current-process-slot`, `lane/status-row-sizing`,
`lane/mix-compile-tcache`) are deleted per policy.

Grooming note (2026-07-10): the LOCAL repo carries ~158 historical
`lane/*` branches from past sessions that `git branch --no-merged main`
cannot vouch for (most were cherry-picked to `main`, so their content
landed but their SHAs read as unmerged). A proper adjudication pass
(content-diff each against `main`, delete the empties, row the real
parked ones here) is queued for a milestone-boundary groom -- do not
mass-delete on `--no-merged` output alone.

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
  floor + trivial leaves). The policy DEBT MARKER (">=2x -> native-call" is
  runtime-suboptimal; corrected policy = INLINE-when-it-fits + native only as
  the over-budget safety valve) was CLOSED 2026-07-02: `compile_function` now
  pre-scans with an empty native set and plans natives only when the pure
  inline attempt exceeds the budget (gs_pingpong ~1.4% better, others neutral).
  The raised-default-`S3_INLINE_BUDGET` half is now
  MEASURED CLOSED (2026-07-02): `docs/perf/rigs/multihot.escript` (8 distinct
  hot heads x 3 distinct leaves each, round-robined) swept `DREAM_JIT_BUDGET`
  64/256/1024/4096 -- FLAT (~1175ms median across the whole 64x range).
  Realistic-size regions (a head + its leaves ~= 40 IR instructions) fit even
  the smallest budget, so the knob only engages on unrealistically large
  regions. Verdict: keep 256; revisit only if a real workload demonstrably
  rejects regions on `Call-inline-budget`.
  Plus the check-layers fix
  (leaf-JIT factory wired at the `dreamvm-cli` composition root, not the `dreamvm`
  L7 crate). S3d (native JIT->JIT call) built + correct but a measured NULL --
  root cause: a ~40us `call_function` process-setup floor confounded the seam
  attribution; scratch-reuse already banked the removable seam cost; the residual
  wall is Tier-1 SHIM execution, which S3d cannot touch. S3d is kept (gated behind
  `unsafe-jit`, the native-call foundation for the recursion class). `unsafe-jit`
  is now in CI (ADR 0009 s5, the >=20% evidence met). Next lever: Tier-2. Detail:
  `experiments/jit-tier2.md` + `-jit-s3-inter-function-inlining.md`.

- **`perf/jit-tier2-core` (Tier-2 increment 1 -- fixnum arithmetic
  specialization).** MERGED to `main` 2026-07-01 (branch deleted local + origin).
  `erlang:+`/`erlang:-` with an X-register destination now specialize to an inline
  fixnum-guarded native `iadd`/`isub` over the tagged word, replacing the
  `shim_bif2` dispatch S3d flagged as the remaining per-op wall; `Term` is
  `#[repr(transparent)]` so the inline slab word-load is a language-guaranteed ABI.
  A guard miss deopts the whole region (a non-fixnum operand is a specialization
  miss, not a BEAM guard failure); the drop-safe `shim_store_int` boxes the result
  via `Term::int`, byte-identical to `IntFastOp::eval`. Measured (`arith_jit`,
  `unsafe-jit`): straight-line fixnum-add leaf raw ratio 7.2x -> **10.5x**;
  `gc_stress:run/2` self-tail loop **2.35x** faster than interp (up from S3b's
  shim-based ~28%). Clears ADR-0009 s5. Remaining Tier-2 increments (comparisons,
  in-range `Mul`, the cross-op unboxed lattice across the S3b backedge) branch
  fresh. Detail: `experiments/jit-tier2.md` "Increment 1".

- **`perf/jit-skip-bitmap` (JIT dispatch net-win).** MERGED to `main` 2026-07-02
  (branch deleted). Replaced the interpreter's thread-local
  `RefCell<HashSet<(module_ptr, ip)>>+FxHash` JIT skip cache with a per-module
  `DreamModule::jit_skip` `OnceLock<Arc<[AtomicBool]>>` bitmap -- the per-call skip
  check is now one relaxed atomic load. **~2-3% recovered** on message-passing
  (13-round interleaved quiet-box A/B), cutting the JIT regression from ~5-7% to
  ~2%. Same branch also carried the **pdict-BIF admission fix** (reject `Bif1`/`Bif2`
  targeting a pdict `BifRef` so the JIT shim never misroutes `erlang:get/1` etc. --
  11 misroutes -> 0, found empirically) and an arc-A dead-code gate cleanup.
  `#[cold]` hook-outlining was tried on top and measured net-neutral -> reverted.
  Detail: `experiments/jit-net-win.md`.

Five earlier efficiency levers (`ets-keyed-select`, `term-alloc-meter`,
`binary-match-onecopy`, `ets-info-size`, `instruction-shrink`) also landed in
`main` 2026-07-01 with their branches deleted. The norm: **delete a perf branch
once it merges** (the retention policy is about keeping PARKED / rejected
experiments, not merged ones).
