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
leaves). S4-S6 (Tier-2) gate on S3. Why unmerged: multi-session structural work;
nothing merges until a live net win exists. Detail: `experiments/jit-tier2.md` +
`docs/crates/dreamvm-jit-cranelift.md` (both reconciled on the branch).

### `perf/decoupled-delivery` -- PARKED (R6)
Scheduler scaling (parallel-scaling close), the co-equal headline. LANDED on the
branch: sub-chunk 3 part A (directory population). Remaining: part B -- the
FIFO-critical send reroute. Why unmerged/parked: environment-fragile, touches the
reserved scheduler/process files, and needs a multi-daemon quiet-host session to
validate. Detail: `experiments/scheduler-decoupled-delivery.md`.

## Merged to `main` (rows retired 2026-07-01)

The five merge-ready efficiency levers landed in `main` and no longer need a
ledger row (the `investigate-later.md` entries now state their done state
directly). Their `perf/*` branches are RETAINED (detailed per-commit history)
until deleted per the retention policy, but their content is in `main`:

- `perf/ets-keyed-select` -- keyed-select fast path (`/2`+`/3`) + match-spec
  compile memo + single-key `get_map_elements`.
- `perf/term-alloc-meter` -- the `term_alloc` meter + `Boxed` 136 -> 56 B.
- `perf/binary-match-onecopy` -- `bs_start_match` one-copy.
- `perf/ets-info-size` -- `ets:info(size)` O(1) for set/ordered_set.
- `perf/instruction-shrink` -- `MakeFun3` boxed, `Instruction` 96 -> 72 B.
