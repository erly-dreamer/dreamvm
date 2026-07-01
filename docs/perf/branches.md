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
fast-follow merge); a branch that merges this session does not need a row.

State legend: **MERGE-READY** (landed, full-workspace green, batched -- just
needs the merge) | **ACTIVE** (in progress) | **PARKED** (stalled or blocked on
a larger effort).

## The two headline closers (the things that move the v0.7 app-latency gate)

### `perf/jit-tier2` -- ACTIVE, blocked on S3
The type-specializing JIT (dispatch-ratio close). LANDED: the Tier-1 leaf surface
is wide -- S0/S0b type-test cohorts (all `Is*` + `IsFunction2`/`TestArity`/
`SelectTupleArity`), S1a/S1b data access (+ map ops, native-record guards), and
S7 live-wiring (the JIT runs live behind `unsafe-jit`: hotness counter, local/
tail/cross-module leaf calls, frame-reuse). **The pivotal result: the live-path
A/B proved the leaf-via-seam is a NET LOSS (~2.4x slower); per-call re-entry
overhead is the ceiling.** So `unsafe-jit` stays OUT of CI, and **S3
(inter-function inlining) is now THE keystone** -- a hot fn + its leaf callees in
ONE native body. S2 (reduction accounting) is NOT owed (loop-free leaves). S4-S6
(Tier-2) gate on S3. Why unmerged: multi-session structural work; nothing merges
until a live net win exists. Detail: `experiments/jit-tier2.md` +
`docs/crates/dreamvm-jit-cranelift.md` (both reconciled on the branch).

### `perf/decoupled-delivery` -- PARKED (R6)
Scheduler scaling (parallel-scaling close), the co-equal headline. LANDED:
sub-chunk 3 part A (directory population). Remaining: part B -- the FIFO-critical
send reroute. Why unmerged/parked: environment-fragile, touches the reserved
scheduler/process files, and needs a multi-daemon quiet-host session to validate.
Detail: `experiments/scheduler-decoupled-delivery.md`.

## Merge-ready efficiency levers (landed, full-workspace green, batched)

### `perf/ets-keyed-select` -- MERGE-READY
The Phoenix.Registry/mnesia keyed-select cliff. LANDED: bound-key + ordered_set
key-range fast path across the WHOLE select family (`/2` and paginated `/3`:
select/select_reverse/select_count/select_delete/match_delete/select_replace);
a per-scheduler match-spec compile memo (~1.38x on a keyed select, `OffHeapTerm`
key so it is GC-move-safe under both flips); and a single-key `get_map_elements`
fast path (skips the resolved-Vec for `#{K:=V}=Map`). Full workspace green
(0 FAILED / 8749). Detail: the branch's `investigate-later.md` (arc-D) +
`crates/dreamvm-ets`, `crates/dreamvm-interp/src/dispatch/maps.rs`.

### `perf/term-alloc-meter` -- MERGE-READY
arc-A groundwork. LANDED: the `dreamvm-term/benches/term_alloc.rs` meter
(construct + clone/drop across shapes, both collector flips) and its first banked
win -- boxing the cold giant `Boxed` variants (`Fun`, `MagicRef`),
`size_of::<Boxed>()` 136 -> 56 B (-59%). The meter's verdict: clone is a flat
~8.6 ns atomic RMW under the shipped flip, so the non-atomic-refcount lever is
LOW value; the remaining arc-A wins (flat-tuple, boxed-payload arena) are
structural reshapes. Detail: `runs/term-alloc-baseline-2026-06-30.md`.

### `perf/binary-match-onecopy` -- MERGE-READY
arc-B partial. LANDED: `bs_start_match` copies the subject ONCE, not twice
(`Arc::<[u8]>::from(&bytes)` vs the old `Arc::from(bytes.to_vec())` double copy) --
a 1 MB binary parsed field-by-field no longer pays a wasted 1 MB copy per match
start. The full refc-binary arc (`Arc<[u8]>`-backed `Boxed::Binary`, zero-copy
sub-binaries) remains. Detail: the branch's `investigate-later.md` (arc-B).

### `perf/ets-info-size` -- MERGE-READY
LANDED: `ets:info(size)` O(n) -> O(1) for set/ordered_set (a maintained counter).
Detail: `crates/dreamvm-ets/src/table.rs`.

### `perf/instruction-shrink` -- MERGE-READY
LANDED: box the `MakeFun3` payload -- `Instruction` enum 96 B -> 72 B, a modest
but A/B-confirmed dispatch win (smaller per-instruction cache footprint under the
18x reduction density). Detail: the branch's `investigate-later.md` +
`crates/dreamvm-ir`.
