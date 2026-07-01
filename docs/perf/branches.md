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

## Still unmerged -- the two headline structural closers

### `perf/jit-tier2` -- ACTIVE, blocked on S3
The type-specializing JIT (dispatch-ratio close). LANDED on the branch: the
Tier-1 leaf surface is wide -- S0/S0b type-test cohorts (all `Is*` +
`IsFunction2`/`TestArity`/`SelectTupleArity`), S1a/S1b data access (+ map ops,
native-record guards), and S7 live-wiring (the JIT runs live behind `unsafe-jit`:
hotness counter, local/tail/cross-module leaf calls, frame-reuse). **The pivotal
result: the live-path A/B proved the leaf-via-seam is a NET LOSS (~2.4x slower);
per-call re-entry overhead is the ceiling.** So `unsafe-jit` stays OUT of CI, and
**S3 (inter-function inlining) is now THE keystone** -- a hot fn + its leaf
callees in ONE native body. S2 (reduction accounting) is NOT owed (loop-free
leaves). S4-S6 (Tier-2) gate on S3. **The S3 design is now RESOLVED on the branch**
(`experiments/jit-s3-inter-function-inlining.md`): true inlining is register-
transparent over BEAM's shared caller-saved X-file, so the first increment **S3a**
(pure loop-free head + pure inlined leaves, whole-region deopt re-run-from-args,
no trampoline/S2/GC-work -- "a bigger leaf") is small and is where `unsafe-jit`
first has a shot at ADR-0009's >=20% (K-swept region-vs-interp bench). S3b (back-
edges/S2/GC-Y) -> S3c (deopt side-table + trampoline) -> S3d (Model-B native call
for recursion) -> S3e (cross-module). Why unmerged: multi-session structural work,
no code yet on S3; nothing merges until a live net win exists. Detail:
`experiments/jit-tier2.md` + `-jit-s3-inter-function-inlining.md` +
`docs/crates/dreamvm-jit-cranelift.md` (all on the branch).

### `perf/decoupled-delivery` -- ACTIVE (R6), blocked on the B.2 reroute
Scheduler scaling (parallel-scaling close), the co-equal headline. LANDED on the
branch: sub-chunks 1-2 (Inbox producer split + `InboxDirectory`), sub-chunk 3
part A (directory population), **part B.1 (consumer-side `ingest` wiring: the
producer-staged buffer is now folded in at `drain_signals`, the universal pre-
observation hook; N=1 byte-identical via a `staged_len` atomic guard)**, and the
**`ExitReason::from_exit_term` prerequisite** (the kill/normal-aware Term->reason
mapping the cross-scheduler Exit reroute needs sender-side). **The full Part B
design is RESOLVED** (`experiments/scheduler-decoupled-delivery.md` "Part B design
(resolved 2026-07-01)"): delivery (stage into the producer, ordered/migration-
stable) vs wakeup (an order-free `Wake(pid)` hint on the surviving per-scheduler
inbox) are split; the reroute centralizes in the single `try_route_cross_sched`
seam; the `io_reply` intercept moves to ingest time; dead-target detection becomes
the directory-absence oracle. Remaining: **B.2 (the FIFO-critical reroute)** then
sub-chunks 4-7. Why unmerged/ACTIVE: B.2 changes live N>1 delivery, touches the
reserved scheduler/process files, and its correctness is a multi-daemon TIMING
property -- gated on the mnesia contended-txn reproducer (S=2,4) + acceptance +
criterion on a clean quiet host. Detail:
`experiments/scheduler-decoupled-delivery.md`.

## Merged + deleted

Five merge-ready efficiency levers (`ets-keyed-select`, `term-alloc-meter`,
`binary-match-onecopy`, `ets-info-size`, `instruction-shrink`) landed in `main`
2026-07-01 and their branches were DELETED (local + origin) -- once merged, the
content is in `main`'s history, so keeping the branch is just noise. The
`investigate-later.md` entries now state their done state directly. This is the
norm: **delete a perf branch once it merges** (the retention policy is about
keeping PARKED / rejected experiments, not merged ones).
