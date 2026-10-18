# Slot-exit reduction: yielding slices, literal moves and re-seat

Design record for the slot exits that remain after the inline map query and
compound `=:=` work ([inline map query record](inline-map-query-2026-10-18.md)).
The brief named three causes: (a) a runtime-built compound argument costing
about 33 reductions per call, (b) a compound literal move costing about 24
reductions, and (c) re-seat and pid-route validation on every slot re-entry.
Measurement changes that picture. (a) does not exist; it is (b). Neither (a)
nor (b) is the main source of slot exits in the `orddict.erl` compile. 84% of
those exits come from yielding BIF slices that surrender the slot while the
reduction budget is unspent. That cause is designed here as fix A, ahead of
the three that were asked for.

## Method

- Clean executable: `cargo build --release -p dreamvm-cli`, default features
  (so the bounded integer native candidate is active), built from
  `9dfad5d24`. The branch has since moved on and `process_kernel.rs` has been
  split into `process_kernel/`. Code is cited by symbol, and file paths are
  given at the current tip.
- Probe executable: the same tree in a scratch copy, plus a counting patch.
  It tags `charge_reductions` with the settlement that is running, records the
  site of every `InterpError::Yielded` the scheduler produces and every
  `finish_slot!`, and records the concrete type of each
  `YieldingBifContinuation` that returns `Yielded`. The counts are the
  difference between the compile run and a bare `halt().` run. The patch is
  measurement only and is not proposed.
- Per-operation cost: `instructions:u` from `perf stat`, the difference between
  a small and a large `N` divided by the extra iterations, as in
  `scripts/perf-rigs/op-cost-instructions.py`. Reductions and slot openings
  come from `process_info(self(), reductions)` and
  `statistics(context_switches)` around the loop. OTP 29.0.5 runs the same
  `.beam` files.
- Compile workload: `compile:file("orddict.erl", [to_kernel, binary])` on the
  614-line OTP 29 `orddict.erl`. The compile runs in a spawned process, so
  reductions are `statistics(reductions)` deltas, not `process_info`.
- Call counts per remote call and per slot came from `gdb` breakpoint hit
  counts, taken at two values of `N` and differenced.
- The probe modules are throwaway modules. Commit 1 of the fix A lane promotes
  them into `scripts/perf-rigs/`.

## Corrections to the premises

### (a) is (b): the "runtime-built" key is a module literal

`map_query_corpus:query_loops/1` builds
`RKey = {v, {list_to_integer("3"), a}}` so that it will be resident rather
than a literal. The OTP 29 compiler folds `list_to_integer("3")` and then the
whole tuple. Each closure that uses `RKey` contains
`{move,{literal,{v,{3,a}}},{x,0}}` (seen with `erlc +to_asm`). The same folding
happens to `{v, {id(3), a}}` when `id/1` is local, because type inference
proves that `id(3)` is `3`. The `noop2(RKey, S)` controls therefore measure a
literal move, and so do the "resident-key" rows in the inline map query
record. Those rows exercised `ResidentInlineMapKey::Activated`, not
`::Resident`.

A compound argument that really is built at run time costs nothing beyond an
atom argument:

| Loop body (native-candidate integer loop) | DREAM red/iter | OTP red/iter | DREAM cs/1000 | OTP cs/1000 |
|---|---:|---:|---:|---:|
| `noop(x, y)` | 3.00 | 3.00 | 0.8 | 0.8 |
| `noop(T, y)`, `T = {v, {id(3), a}}` built where it cannot fold | 3.00 | 3.00 | 0.8 | 0.8 |
| same, `T` a list, map or 100-byte binary | 3.03 to 3.11 | 3.00 | 0.8 | 0.8 |
| same, `T` from a fun environment, a sub-term, or after a GC | 3.00 to 4.00 | same as DREAM | equal | equal |
| `noop({v, {3, a}}, y)`, literal | 43.04 | 3.00 | 10.8 | 0.8 |
| `noop(#{a => {1, 2}, b => 2}, y)`, literal | 43.06 | 3.00 | 10.8 | 0.8 |
| `noop({v, 3}, y)`, flat literal | 43.02 | 3.00 | 10.8 | 0.8 |
| `noop(<<"...">>, y)`, 50-byte literal binary | 39.01 | 3.00 | 9.8 | 0.8 |
| `noop([1, ..., 100], y)`, literal | 52.13 | 3.00 | 12.8 | 0.8 |
| `noop(L1, L2)`, two compound literals | 83.04 | 3.00 | 20.7 | 0.8 |
| `{N, {v, {3, a}}}`, literal as a tuple element | 37.03 | 1.00 | 9.3 | 0.3 |

Instructions per iteration: atom argument 9,466; runtime tuple 11,708;
literal tuple 17,188 (flat 17,243, deep 17,280, binary 17,362). A literal
move costs about 7.7k instructions directly, plus a slot round trip of about
36k every 100 moves (budget exhaustion at about 40 reductions a move).

The charge depends on the process, not the literal. The same literal move
costs 41 reductions in one probe module and 29 in another (see the root cause
of fix C).

### Slot exits in the compile are yielding BIF slices, not literal moves

| | OTP 29.0.5 | DREAM |
|---|---:|---:|
| slot openings (`statistics(context_switches)`) | 1,633 to 1,645 | 41,932 to 42,089 |
| reductions (`statistics(reductions)`) | 2,130,570 | 24,540,808 |
| garbage collections | 534 | 151 |
| user instructions, whole run / bare startup | | 43.38G / 4.59G |

Why each slot ended, from the probe run (compile minus startup):

| Slot end | Count | Share |
|---|---:|---:|
| yielding BIF slice returned `Yielded` with budget left | 35,383 | 84% |
| - `maps:from_list/1` (`dreamvm_bif_maps::from_list::Construction`) | 18,181 | |
| - `maps:next/1` (`dreamvm_bif_maps::next::Next`) | 16,255 | |
| - term-order comparison (`dreamvm_bif_erlang::cmp::ComparisonContinuation`) | 392 | |
| - `--` (`SubtractContinuation`), `term_to_binary` | 247 | |
| root-inventory `Retry` of a settlement (`get_map_elements`, pending and non-send materialization, send) | 4,193 | 10% |
| reduction budget exhausted | 824 | 2% |
| receive wait | 427 | 1% |
| interpreter `Yield` at a `CallExt` (code loading) | 454 | 1% |

The compile charged 24.5M reductions against OTP's 2.1M. Yielding BIF slices
charged 16.9M of those. Literal moves charged 1.4M, from 22,715 operand
materializations. At 4,000 reductions a slot, literal moves can account for
at most about 350 of the 42k slot openings. They matter for the reductions
parity row and for call-heavy loops, not for this compile's slot count.

### Slot exits are now a small share of compile time

Prototype of fix A (an environment-gated `continue` at the scheduler site
below), probe executable, same compile:

| | Slot openings | Reductions | Instructions | Result hash |
|---|---:|---:|---:|---:|
| as is | 41,932 | 24,540,808 | 43.81G | 61993441 |
| yielding slices continue in the slot | 10,850 | 25,521,013 | 43.37G | 61993441 |

Removing 31k round trips saved 0.44G, about 1% of the compile. On this
workload, slot exits are a parity problem (context switches and reductions)
and a latency problem, not a throughput problem. The compile's instructions go
to engine work: 224k map-update settlements, 46k `update_record`
materializations (none of which charge reductions), and the yielding
`maps:next/1` and `maps:from_list/1` slices themselves. `maps:from_list/1` on 3
pairs costs 243k instructions and 1,008 reductions, against OTP's 1 reduction.
Those costs belong to the allocation and engine leads, not to this record.

## Per-operation rows for the differential

Reductions per call, minus a `fun() -> ok end` control, and slot openings per
call. Maps hold `{{k, I}, I}` entries.

| Operation | OTP red | DREAM red | OTP cs | DREAM cs | DREAM instructions |
|---|---:|---:|---:|---:|---:|
| `maps:from_list/1`, 3 pairs | 1.03 | 1,007.66 | 0.001 | 3.001 | 243k |
| `maps:from_list/1`, 40 pairs | 21.57 | 3,233.09 | 0.006 | 8.002 | |
| `maps:to_list/1`, 10 | 3.21 | 1,465.39 | 0.002 | 5.003 | |
| `maps:fold/3`, 10 | 58.08 | 2,481.97 | 0.015 | 5.253 | |
| `maps:next(maps:iterator(M))`, 3 | 5.04 | 749.82 | 0.003 | 2.002 | 253k |
| `maps:keys/1`, 40 | 3.45 | 6,857.94 | 0.002 | 16.255 | |
| `sets:fold/3`, 40 (version 2) | 369.89 | 10,402.34 | 0.093 | 5.429 | |
| `A < B`, lists of 3 two-tuples | 0.01 | 108.01 | 0.001 | 12.001 | 562k |
| `A < B`, lists of 10 two-tuples | 0.04 | 279.04 | 0.001 | 19.001 | |
| `L -- [3]`, 10 elements | 1.03 | 39.27 | 0.002 | 0.105 | |
| `lists:member/2`, 3 atoms | 3.00 | 27.03 | | | |
| `L ++ [x]`, 2 elements | 2.01 | 34.07 | | | |
| move of a compound literal | 0 | 28 to 40 | 0 | 1 per ~100 | 7.7k |
| `R#r{a = N}` (`update_record`) | 1.00 | 1.00 | | | |
| `M#{a => N}`, 3 keys | 1.00 | 5.05 | | | |
| `M#{a => N}`, 65 keys | 1.03 | 133.40 | 0.3/1000 | 34/1000 | |
| `erlang:yield/0` round trip | | | | | 36.5k |
| remote call from a native-candidate loop | | | | | 51.3k (local 9.5k) |

## Fix A: a yielding slice continues in the slot while budget remains

### Root cause

`run_one_slot` (`crates/dreamvm-sched/src/run_loop/mod.rs`) resumes a
resident yielding BIF at the top of its in-slot loop through
`ActiveBeamKernelResidentScope::resume_running_yielding_bif`
(`crates/dreamvm-sched/src/process_kernel/active_scope/resident_bif.rs`).
A continuation returns `YieldingBifStep::Yielded { reductions }` whenever an
engine step reports `Pending`. Engine steps are bounded at 64 work units
(`advance_semantic_pair(..., 64)`, `advance_map_snapshot`), so `Yielded` means
one bounded slice is done, not that the budget is spent. The scheduler arm
`Ok(RunningYieldingSlice::Yielded)` always `break`s with
`InterpError::Yielded`, which closes the slot. The comment at the
`ResidentYieldingBifReady` arm states the rule this follows: "only its own
Yielded step surrenders the scheduler." The rule is wrong for BEAM
compatibility. A 3-pair `maps:from_list/1` takes three slots.

### What OTP does

A yielding BIF traps only when it runs out of reductions.
`maps_from_list_1` (`erts/emulator/beam/erl_map.c:612`) runs through
`erts_ycf_trap_driver` with `iterations_per_red = 40` and yields when
`ERTS_BIF_REDS_LEFT` is exhausted. A trap re-enters through the trap export as
an ordinary call in the same slot. The process is scheduled out only when
`FCALLS` is non-positive. Signals are handled at schedule-out, so a long
yielding BIF still lets an exit signal in at the next real slot boundary.

### Design

- In the `Ok(RunningYieldingSlice::Yielded)` arm, if `task.interp.fcalls > 0`,
  add the slice's elapsed time to `operand_materialization_elapsed` (as the
  other in-slot `continue` arms do) and `continue`. Otherwise keep the current
  `break`.
- The loop top already runs, before every resume, the
  `has_resident_yielding_bif() && has_pending_signals()` check, which moves the
  process to `Waiting` and services signals. Continuing in the slot therefore
  keeps today's signal priority between slices. Nothing new is needed.
- Progress: every in-slot continuation must charge at least one reduction.
  `resume_running_yielding_bif` charges `max(reductions, 1)` for a `Yielded`
  step. Otherwise a continuation that yields with zero reductions and no
  progress would spin inside one slot. Today that would only waste slots; after
  the change it would be a livelock. This is a hard invariant, so it is
  enforced in the one place every slice passes through, not in each BIF.
- Correct the comment at the `ResidentYieldingBifReady` arm. Change the
  `RunningYieldingSlice::Yielded` documentation in
  `crates/dreamvm-sched/src/process_kernel/yielding.rs` to say that the slice
  ended, not that the slot did.

### Invariants

- A slot still ends exactly when `fcalls <= 0`, on a wait, a trap, a terminal,
  or a signal service. This is the OTP rule.
- The continuation's roots stay in the interpreter's resident yielding holder
  across slices. `continue` does not change custody, because the same
  `RunLease` and `heap_scope` stay open. That is the custody the existing
  `ResidentYieldingBifReady` `continue` already relies on for the first slice.
- Garbage collection: a slice that needs the collector already returns
  through its own refusal path (`TrapInstalled`, `Retry` or failure), not
  through `Yielded`. Fix A changes no collection point.

### Failure modes

- A continuation that never completes and always charges reductions now uses
  whole slots instead of yielding after each slice. Wall time per slot is
  bounded by the 4,000-reduction budget times the per-reduction work. Today
  that bound is one slice. Latency for other processes is still governed by
  the budget, as in OTP. The rule that one reduction costs bounded work is
  what makes this safe, and fix B is the check on that rule.
- The `max(reductions, 1)` floor changes `process_info(reductions)` by at most one per
  slice. With fix B in place, a slice is long enough that this is below OTP's
  own granularity.

### Test plan

Failing-first:

1. `crates/dreamvm-cli/tests` differential against OTP with a real fixture: a
   loop of 1,000 `maps:from_list/1` calls on 3 pairs, 1,000 `maps:next/1` calls,
   and 1,000 `A < B` calls on 3-element compound lists. Assert slot openings
   per 1,000 calls of at most 2 (OTP gives 1 to 3). This is red today (3,001,
   2,002 and 12,001).
2. A scheduler unit test with a stub continuation that returns
   `Yielded { reductions: 0 }` three times and then `Complete`. Assert one slot
   and three charged reductions. This is red today (four slots) and pins the
   floor.

Green before and after:

3. The existing yielding-BIF exit-signal tests: a `maps:from_list/1` of 100,000
   pairs killed by `exit(Pid, kill)` mid-construction exits with `killed`, and
   a linked exit arrives in the same position as on OTP.
4. `erlang:process_info(P, reductions)` sampled during a long
   `maps:from_list/1` keeps increasing, and a second runnable process makes
   progress (fairness at `+S 1`).

Performance: the orddict compile slot count and the `maps_*` and `cmp` rows
above.

### Commit sequence

1. `test(dreamvm-cli): pin yielding BIF slot openings against OTP`. Tests 1
   and 3, plus promotion of the slot and map probes into `scripts/perf-rigs/`.
2. `fix(dreamvm-sched): continue yielding BIF slices inside the open slot`.
   Test 2, the arm change, the floor and the comments.
3. `docs(perf): record the yielding slice run`.

### Expected gain and risk

- orddict compile: 41.9k to about 10.9k slot openings (measured with the
  prototype), with an identical compile result. About 1% of instructions.
- `A < B` row: 677k to 408k instructions per call (probe build, -40%).
  `maps:from_list/1` on 3 pairs: -18%.
- After fix A, budget exhaustion becomes the main source of slot exits:
  24.5M reductions divided by 4,000 is about 6.1k. Fix B removes most of it.

Risk: low. Two lines of control flow and one floor, in front of unchanged
continuations. Scheduler fairness is the axis to watch, and tests 3 and 4 pin
it.

Files: `crates/dreamvm-sched/src/run_loop/mod.rs` (the arm),
`crates/dreamvm-sched/src/process_kernel/active_scope/resident_bif.rs`
(the floor), `crates/dreamvm-sched/src/process_kernel/yielding.rs`
(documentation).

## Fix B: reduction parity for yielding map BIFs and compound comparison

### Root cause

Two separate overcharges.

1. Yielding map BIFs charge engine work rather than OTP's per-BIF rate.
   `maps:from_list/1` charges 1,008 reductions for 3 pairs, while OTP charges 1
   per 40 iterations (`erl_map.c:612`, `iterations_per_red = 40`).
   `maps:next/1`, `maps:keys/1`, `maps:to_list/1` and `maps:fold/3` charge
   250 to 2,000 times OTP's cost (table above). The charge reaches the
   interpreter through `charge_resident_yielding_reductions`, unchanged from
   each continuation's `reductions` field, and most of that field is engine
   work (`YieldingMapSnapshotStep::Pending { reductions }` and
   `YieldingSemanticStep::Pending { reductions }`).
2. Compound term-order comparison (`<`, `>=` and the related operators and
   tests) is a yielding continuation (`ComparisonContinuation` in
   `crates/dreamvm-bif-erlang/src/cmp.rs`). OTP's `erts_cmp` never yields and
   charges nothing beyond the instruction (`A < B` on two 3-element lists:
   0.01 reductions a call on OTP, 108 and 12 slot openings on DREAM).
   `bounded_compound_exact_equality` in the same file already decides `=:=`
   inline. Ordering has no such path.

### Design

- **B1: charge OTP's rate.** Each map continuation counts its own logical
  iterations (entries visited, pairs consumed) and reports
  `reductions = iterations / OTP_rate` (rounded up, at least 1 per slice under
  fix A's floor). Engine work units stop being converted to reductions; they
  stay a bound on slice length. The rate for each BIF comes from its OTP
  source: `iterations_per_red` passed to `erts_ycf_trap_driver` for
  `maps:from_list/1`, `maps:from_keys/2`, `maps:keys/1` and `maps:values/1`
  (`erl_map.c:607`, `:631`, `:1243` and `:2300`), and the
  `ERTS_BIF_REDS_LEFT / ORDERED_ITER_FACTOR` batch and `BUMP_ALL_REDS` in
  `erts_internal_map_next_3` (`erl_map.c:3636`, `:3662` and `:3695`), which
  serves `maps:next/1`, `maps:to_list/1` and the iterator-based folds. The
  lane cites each line it uses. Reductions are not a strict BEAM
  contract, but `process_info(reductions)`, `statistics(reductions)` and the
  slot count are observable, and the differential pins them to within a small
  tolerance, not exactly.
- **B2: inline bounded term order.** Extend lead 1's bounded walker
  (`RegionSetTermRef::exact_equal_bounded` in
  `crates/dreamvm-term/src/execution_word/region_set/storage/inline_exact.rs`)
  with a bounded `term_order_bounded` that returns `Less`, `Equal`, `Greater`
  or `Undecided`, with the same pending stack and 4,096-unit budget. Call it
  from the `<`, `>`, `=<`, `>=`, `==` and `/=` BIF bodies and from the
  `is_lt`, `is_ge`, `is_eq` and `is_ne` tests before any holder exists.
  `Undecided` falls back to the unchanged `ComparisonContinuation`. Term order
  follows OTP `erts_cmp_compound` (`erts/emulator/beam/utils.c:1658`): number-type ordering with
  integer and float equality for `==`, atom text order, tuple arity before
  elements, map size then keys in term order, and the existing semantics for
  bignums and floats.

### Invariants

- One resumable authority per operation (ADR 0048). B1 changes only the
  number reported. B2 is a pure pre-decision in front of the engine, as in
  lead 1.
- The engine's work bound per slice is unchanged. Only its conversion to
  reductions changes.

### Failure modes

- B1: undercharging a BIF whose work does not track OTP's iteration count
  (for example a `maps:from_list/1` with many hash collisions). The slice
  bound still caps wall time per slice, and fix A's budget check caps the slot.
- B2: a wrong order is silent. The property and differential tests are the
  gate, as for lead 1.

### Test plan

Failing-first, as real fixtures differenced against OTP:

1. Reductions per call within a tolerance (|DREAM - OTP| <= max(2, 10% of OTP))
   for every map row in the table, at sizes 3, 10, 32, 33 and 1,000. The
   Flat/HAMT boundary is at 32 entries on both VMs.
2. `A < B`, `A >= B`, `A == B` and `A /= B` over the
   `map_query_corpus:keys/0 ++ extra/0` matrix, nested one level in a tuple and
   a list. The printed results are byte-identical to OTP. Then a slot-opening
   row: 0 per 1,000 for 3-element compound lists.
3. A proptest in `dreamvm-term`: `term_order_bounded` agrees with the engine
   comparison on random terms whenever it decides, and is `Undecided` past the
   budget.

### Commit sequence

1. `test(dreamvm-cli): pin map BIF reductions and compound order against OTP`.
2. `fix(dreamvm-bif-maps): charge OTP's iteration rate for map traversal and construction`.
3. `test(dreamvm-term): property-check bounded term order against the engine`.
4. `perf(dreamvm-term): decide bounded compound term order in one read loan`.
5. `perf(dreamvm-interp): order compound terms inline before the comparison continuation`.
6. `docs(perf): record the reduction parity run`.

### Expected gain and risk

orddict compile: yielding-BIF reductions fall from 16.9M toward OTP's
magnitude, total reductions toward about 4M to 6M, and budget exits from about
6.1k (after fix A) to about 1k to 1.5k. That leaves about 5k to 6k slot
openings, nearly all of them the retries below. B2 removes 108 to 279
reductions and all 12 to 19 slot exits from each compound comparison, and most
of its 562k instructions.

Risk: B1 low (it changes accounting, not results). B2 medium, for the same
reasons as lead 1.

Files: B1 is `crates/dreamvm-bif-maps/src/next.rs` and
`crates/dreamvm-bif-maps/src/from_list.rs`, plus the other `dreamvm-bif-maps`
continuations that report engine work. B2 is
`crates/dreamvm-term/src/execution_word/region_set/storage/inline_exact.rs`,
`crates/dreamvm-bif-erlang/src/cmp.rs` and the comparison-test dispatch in
`crates/dreamvm-interp/src/dispatch/guards.rs`.

## Fix C (findings a and b): move a compound literal without leaving the instruction

### Root cause

`Dispatcher::op_move` and `op_move_local` (`crates/dreamvm-interp/src/dispatch/data.rs`)
handle `ModuleValue::Small`, `Atom` and `Nil` inline in
`try_publish_move_literal_immediate`. For `ModuleValue::Image`,
`ProcessImpl::prepare_operand` (`crates/dreamvm-interp/src/resident/direct_prepare.rs`)
installs a `ResidentOperandCohort`, nils the destination and returns
`InterpError::OperandMaterializationRequested`. The dispatcher leaves
`run_slot`. The scheduler's `settle_running_non_send_materialization` calls
`ActiveBeamKernelResidentScope::install_running_operand_materialization`
(`crates/dreamvm-sched/src/process_kernel/active_scope/materialize.rs`), and
re-enters the dispatcher, which replays the `move` against the ready holder.
The same path serves `put_tuple2` elements, call arguments and every other
operand that names an image literal.

The install has three tiers. In the compile, 92% of the 22,715 requests hit
the first tier: `RegionSetOwner::try_reuse_activated_module_literals_inner`
(`crates/dreamvm-term/src/execution_word/region_set/storage/owner_import.rs`)
finds the copy made by an earlier move in the process's literal-origin vector
(ADR 0049, "Qualified literal identity metadata") and returns that copy's
word. 1,905 requests (8%) copied the literal for the first time through
`try_install_prepared_direct_module_literal_batch`. Two needed the complete
root inventory.

The 28 to 43 reductions are an accounting artefact of the hit path. It charges
128 work units twice for selection, then 128 for every step of the binary
search in `LiveB5Source::lookup_borrowed_literal_origin`
(`crates/dreamvm-term/src/execution_word/region_set/storage.rs`), plus
qualification work. `install_running_operand_materialization` then converts
32 units to one reduction. The charge grows with the logarithm of the number
of distinct literals the process has touched, which is why the same move costs
41 reductions in one module and 29 in another. The 7.7k instructions are the
interpreter exit, the scheduler arm, `begin_fragment_heap_copy`,
`LiveB5Source::open_region_set_detach`, publication-marker validation, the
holder allocation and the replay.

### What OTP does

`move(Src, Dst) { $Dst = $Src; }` (`erts/emulator/beam/emu/instrs.tab:606`).
A literal is a tagged pointer into the module's literal area. It is never
copied for a register move and is not counted as heap. Copying happens only at
purge (`erts_check_copy_literals_gc_need`,
`erts/emulator/beam/beam_bif_load.c:1006-1085`) and when a message or ETS copy
leaves a literal area that is being purged (`size_object_x` and
`copy_struct_x` with `erts_literal_area_t`, `erts/emulator/beam/copy.c:88-133`).
Zero reductions.

### Design

**C1. Inline reuse hit; no ADR.** Make the first tier an inline, read-only
decision taken before any holder exists, as lead 1 did for map queries:

- `dreamvm-term`: add `RegionSetOwner::reused_module_literal_word(&self,
  lease, selection) -> Option<ExecutionWord>`. It runs exactly the
  qualification `try_reuse_activated_module_literals_inner` runs today
  (`matches_reuse_vm`, `qualify_reused_roots`,
  `lookup_borrowed_literal_origin`, `direct_coordinate` or
  `validate_external`), with no charge callback and no
  `begin_fragment_heap_copy`. A read needs no destination binding: the word
  already belongs to this owner and nothing is published into the owner. The
  existing reuse function then calls it, so the qualification has one
  implementation.
- `dreamvm-gc`: forward it on `ProcessTermScope`.
- `dreamvm-process`: add `reused_module_literal_word(selection)` to
  `CurrentProcessHeapBackend` (`crates/dreamvm-process/src/resident_ops.rs`),
  implemented in `resident_ops/heap_backend.rs`.
- `dreamvm-interp`: `try_publish_move_literal_immediate` handles
  `ModuleValue::Image`. Under the same gates as today (no `resident_operand`
  holder, a term context, an activated module in this VM), it asks the term
  lender for the reused word. On `Some(word)` it reserves the destination and
  writes the word, as for an immediate. On `None` it returns `Ok(false)`, and
  the unchanged engine path copies the literal and records the origin. Every
  other operand site that reaches `prepare_operand` with a literal (put
  tuple elements, call and BIF arguments) takes the same probe first.
- Reductions: a hit charges nothing, like OTP. A miss keeps today's charge for
  the copy it actually performs. Separately, drop the 128-unit charge per
  binary-search step on the miss path: the search is O(log n) over a vector
  bounded by the process's own literal set and is not work proportional to the
  term.

**C2. Shared literals; ADR required, not recommended now.** Making a register
word refer directly to the module's literal Fragment, as OTP does, would
remove the first-touch copy and the per-process origin vector. It would also
change ADR 0049's process-owned graph and ADR 0013's word ownership: a
non-moving external literal edge in every root and heap scanner, purge-time
copy-out matching OTP's `erts_check_copy_literals_gc_need`, and new message
and ETS copy rules. The compile shows 8% misses, about 1.9k first-touch
copies. That does not justify reopening the representation. Revisit only if a
workload shows first-touch copies dominating after C1. Record that trigger in
the continuation plan, not as a backlog item without one.

### Invariants

- The origin vector is weak metadata (ADR 0049). A word read from it under the
  read loan is written to its register before any collection can run: there is
  no allocation and no yield between the read and the write. Collection still
  rewrites or prunes entries through the existing forwarding map.
- Physical aliasing (`erts_debug:same/2` on repeated fetches of one literal,
  pinned by the `map_ops_test` fixture) is preserved: a hit returns the same
  word the engine path would have returned.
- No new `unsafe`. The read uses the existing audited `LiveB5Source`
  accessors.
- ADR 0048: the engine path remains the only installer. C1 is a pure
  pre-decision that either returns an existing word or declines.

### Failure modes

- A stale origin after a collection that moved the copy. The existing
  `direct_coordinate` validation rejects it, and C1 returns `None` (the engine
  path then refreshes it). The lane adds a fault test for this.
- A literal from another VM's activated module. `matches_reuse_vm` rejects it
  before any lookup, as today.

### Test plan

Failing-first:

1. Differential fixture: the literal-argument and literal-element rows above.
   DREAM reductions per iteration equal OTP's (3.00 and 1.00), and slot
   openings per 1,000 are at most 1. This is red today (43.04, 37.03, 10.8).
2. `dreamvm-term` unit tests: `reused_module_literal_word` returns the same word
   as `try_reuse_activated_module_literals` for a hit, `None` for a miss and for
   a foreign VM, and `None` after a moving collection invalidates the stored
   coordinate.

Green before and after:

3. `erts_debug:same/2` literal-identity fixture across a collection and across
   `code:purge/1`.
4. `map_query_corpus` and the `inline_map_query` suites. Their "resident" key
   rows are literal rows; rename them, and add a key that really is resident,
   built by `binary_to_term(term_to_binary(K))`, so that
   `ResidentInlineMapKey::Resident` is covered.

### Commit sequence

1. `test(dreamvm-cli): pin literal operand reductions against OTP`. Test 1 and
   the corpus rename and extra key from test 4.
2. `refactor(dreamvm-term): expose literal-origin reuse as a read-loan query`.
   Test 2. The existing reuse function routes through the new query.
3. `perf(dreamvm-interp): publish reused module literals without leaving the instruction`.
   Also `dreamvm-gc` and `dreamvm-process` forwarding.
4. `fix(dreamvm-term): stop charging per binary-search step on literal reuse`.
5. `docs(perf): record the literal operand run`.

### Expected gain and risk

- Literal argument call: from 17.2k to about 9.5k instructions, plus about 360
  fewer per iteration from no longer amortizing a slot round trip. Literal
  rows go from about 40 reductions to OTP's count, and from 10 to 1 slot
  openings per 1,000.
- orddict compile: about 20.8k of 22.7k operand materializations become
  inline, which removes about 1.3M of 1.4M operand reductions. That is a few
  hundred slot openings once fixes A and B land, and about 0.2G instructions.

Risk: low. The query reuses an existing qualification and adds no new
publication path.

Files: `crates/dreamvm-term/src/execution_word/region_set/storage/owner_import.rs`,
`crates/dreamvm-term/src/execution_word/region_set/storage.rs` (the lookup),
`crates/dreamvm-gc/src/heap/scope_install.rs`,
`crates/dreamvm-process/src/resident_ops.rs`,
`crates/dreamvm-process/src/resident_ops/heap_backend.rs`,
`crates/dreamvm-interp/src/dispatch/data.rs`,
`crates/dreamvm-interp/src/resident/direct_prepare.rs`. No scheduler file is
involved.

## Fix D (finding c): re-seat and pid-route validation

### Root cause

From a native-candidate integer loop, a remote call costs 51.3k instructions
against 9.5k for a local one. `gdb` counts 23 calls to
`ProcessPublication::resolve_route_key` and 2 to `generation_key` per remote
call. An `erlang:yield/0` round trip makes 6 and 2. The release profile of the
remote loop puts `resolve_route_key` at 10%, `drop_in_place<ResolvedPidRoute>`
at 4%, `generation_key` at 2.4% and `PidDirectory::resolve_route_in_runtime`
at 2%. That is about 19%, or 9.7k instructions per call, roughly 350 per
lookup including the `Arc` clone and drop.

Where the lookups come from (backtraces sampled in steady state):

- Under ADR 0053, the integer native path (`NativeLocalCallEntryMode::Direct`)
  returns its `RunLease` at every handoff. A remote call from native code
  becomes `ParkExternal`, then a lease restore, then
  `ProcessKernel::drive_same_beam_slot` for the interpreter callee, then a
  restore, then `ProcessKernel::drive_native_local_call` to resume
  (`crates/dreamvm-sched/src/process_kernel/kernel/drive.rs`). That is two full
  lease cycles per call.
- Each lease cycle runs five
  `ResidentStore::current_address_with_runtime` route lookups:
  `observe`, then `resident_has_pending_owner_exit` (`observe` and
  `prevalidate_address_with_runtime`), then `lease_pid` (`observe` and
  `prevalidate_lease`).
- `RunLease::with_active_beam_owner`
  (`crates/dreamvm-sched/src/resident_store.rs`) runs
  `prevalidate_extracted_with_runtime` on every projection of an armed lease,
  as an `.expect`. That is one `directory_generation_with_runtime`
  (`generation_key`) and two route resolutions, because
  `validate_route_with_runtime` resolves the route a second time instead of
  using the one just observed. `drive_native_local_call` projects the lease
  three times (return-control lookup, `prepare_external_caller`, outcome
  publication). `RunLease::restore_origin` runs `prevalidate` once more.
- `ActiveBeamKernelResidentScope::has_current_staged_arrival` adds one more
  route lookup per interpreter drive.

The checks on an armed lease are assertions of invariants. They cannot fail
while this scheduler holds the body, but each one pays for three shard
`RwLock` reads, three SipHash lookups and an `Arc` clone and drop.

### Design

**D1. Lease-local validation; no ADR.**

- `ResidentStore::prevalidate_extracted_with_runtime`: resolve the route once
  and pass the observation into `validate_route_with_runtime`, which already
  accepts `observed`. One resolution instead of two, on every path. Pure
  deduplication.
- `RunLease` keeps the `ResolvedPidRoute` (the live cell's `Arc`, generation
  and epoch) observed when the lease was taken. `with_active_beam_owner` and
  `RunLease::prevalidate` check the lease-local state
  (`prevalidate_extracted_local_with_runtime`, which takes no directory lock),
  then re-decode only that retained cell's state. That is one cell `RwLock`
  read, with no shard lock, no hash and no `Arc` traffic. The complete
  directory proof stays at lease acquisition and at the final restore. If the
  directory can retire or replace a live cell for the key without first
  moving that cell to `Closing` or `Dead` (see `ProcessPublication`'s close
  path in `crates/dreamvm-process/src/live_set.rs`), the cell-local check
  misses it. The lane proves it cannot, or keeps the full check at that one
  boundary.
- `drive_native_local_call` and `drive_selected_beam` with `exact`: take the
  lease first (`lease_pid` already observes and prevalidates), compare the
  lease's address with the expected one, and read the pending owner exit from
  the leased body. That replaces three `observe` calls and a
  `prevalidate_address`.

**D2. Keep the lease across a native and interpreter handoff; amends ADR
0053.** ADR 0053 states: "Admission consumes the actual production RunLease.
Return, yield, interrupt and deopt return that lease once before queue or park
publication. Resume consumes a fresh lease." That rule is the reason for two
lease cycles per external call. The scoped term path already enters native
code inside the dispatcher's live slot (`SelectedNativeExecutor::enter_in_scope`
and `SelectedNativeContinuation::resume_in_scope`, behind
`scoped-term-control-jit`), while `run_dispatcher_with_native_term_entry`
declines `Direct` entries. D2 gives the integer `Continuation` in
`crates/dreamvm-jit-cranelift/src/native_code_service/execution_word_invocation.rs`
the same in-scope entry and resume, so `ParkExternal` hands the call to the
live dispatcher and the return resumes native code in the same slot without
restoring the resident. That needs an ADR 0053 amendment covering custody,
root publication at the handoff, and the interruption rules. It follows the
scoped-term precedent and is not a new invocation authority. It also collides
with the C1 cutover's lease work (below). Size it after D1 lands, from D1's
remaining remote-call cost.

### Invariants

- D1: an armed lease is still proved complete at acquisition and at restore.
  Within the lease, only the scheduler holding the body can change its
  lease-local state.
- D2: every term reconstructs into the canonical interpreter inventory before
  the native banks retire, as ADR 0053 already requires for the generated
  external caller. Only lease custody changes.

### Failure modes

- D1: a migration or close that changes the directory without touching the
  retained cell. The proof obligation above covers it, and a loom-free
  concurrency test that closes a resident from a peer scheduler while its
  lease is armed pins it.
- D2: a signal or purge arriving between native and interpreter while the
  lease stays armed. Under ADR 0053 these are handled at the lease return;
  under D2 they must be polled at the same handoff points.

### Test plan

Failing-first:

1. `dreamvm-sched` test-observability counter for `resolve_route_key` calls:
   assert at most 2 per `erlang:yield/0` round trip and at most 6 per native
   remote call. Today the counts are 6 and 23.

Green before and after:

2. The existing migration, offline-evacuation and pid-route suites, and
   `shutdown_live_set`.
3. Exit signal to a process in a native remote-call loop (`exit(P, kill)` and a
   linked crash), against OTP.
4. `jit_callext_native_a:hot/1` and the ADR 0053 qualification fixtures.

Performance: `remote_self`, `remote_peer` and the `yield` row, plus
`par_remote` at `+S 8`.

### Commit sequence

1. `test(dreamvm-sched): count pid-route lookups per slot and per native external call`.
2. `perf(dreamvm-sched): resolve the pid route once per extracted prevalidation`.
3. `perf(dreamvm-sched): validate an armed lease against its retained route cell`.
4. `perf(dreamvm-sched): lease exactly once before driving a native or same-slot resident`.
5. `docs(perf): record the re-seat run`.
6. D2, after an ADR 0053 amendment: `docs(adr): keep the run lease across a direct native external call`,
   then the jit-cranelift and run-loop change.

### Expected gain and risk

- D1: about 19 of 23 lookups per native remote call (about 6k to 8k of 51.3k
  instructions), and about 4 of 8 per ordinary slot round trip (about 1.5k to
  2k of 36.5k, which also helps every remaining exit). On the orddict compile,
  under 0.1G. The compile barely enters native loops.
- D2: most of the 41.8k gap between a native-loop remote call and a local
  call. Not measured; estimate after D1.

Risk: D1 low to medium (concurrency proof obligation). D2 medium to high
(ADR, custody, signals).

Files: D1 is `crates/dreamvm-sched/src/resident_store.rs`,
`crates/dreamvm-sched/src/process_kernel/kernel/drive.rs`,
`crates/dreamvm-sched/src/selected_native_execution.rs` (projection count),
and possibly `crates/dreamvm-process/src/live_set.rs` and
`crates/dreamvm-process/src/pid_directory.rs` (a cell-state read).
D2 adds `crates/dreamvm-jit-cranelift/src/native_code_service/execution_word_invocation.rs`
and `crates/dreamvm-sched/src/run_loop/mod.rs`
(`run_dispatcher_with_native_term_entry`).

## Remaining exits, not designed here

- **Root-inventory retries, 4.2k (10%).** `Retry` from the `get_map_elements`
  settlement (1,687), pending materialization (1,264), non-send
  materialization (904) and send (338) each yield the slot. Find out why the
  root inventory refuses this often before designing anything. If it is
  scratch capacity, a reserve-and-retry inside the slot fits the same fix A
  rule.
- **`update_record` (46k) and map update (224k) settlements** charge almost no
  reductions and cause no slot exits, but every one leaves the dispatcher for
  the scheduler. They belong to the allocation lead. They are the larger share
  of compile instructions.

## Lane fencing

| Fix | Crates and files | Shares with |
|---|---|---|
| A | `dreamvm-sched`: `run_loop/mod.rs` (one arm), `process_kernel/active_scope/resident_bif.rs`, `process_kernel/yielding.rs` | D2 (`run_loop/mod.rs`, a different function) |
| B1 | `dreamvm-bif-maps`: `next.rs`, `from_list.rs` and sibling continuations | none |
| B2 | `dreamvm-term` `inline_exact.rs`; `dreamvm-bif-erlang` `cmp.rs`; `dreamvm-interp` `dispatch/guards.rs` | lead 1 files (landed) |
| C1 | `dreamvm-term` `owner_import.rs`, `storage.rs`; `dreamvm-gc` `scope_install.rs`; `dreamvm-process` `resident_ops.rs`, `resident_ops/heap_backend.rs`; `dreamvm-interp` `dispatch/data.rs`, `resident/direct_prepare.rs` | none of A, B or D |
| D1 | `dreamvm-sched` `resident_store.rs`, `process_kernel/kernel/drive.rs`, `selected_native_execution.rs`; maybe `dreamvm-process` `live_set.rs`, `pid_directory.rs` | D2 |
| D2 | D1 plus `dreamvm-jit-cranelift` `execution_word_invocation.rs`, `run_loop/mod.rs` | A, D1; needs an ADR 0053 amendment |

A, B1, C1 and D1 can run in parallel. A and D2 both edit `run_loop/mod.rs`
in different functions, so land A first. The process_kernel split lane owns
`process_kernel/`. A and D1 touch two of its new files; sequence them after
that lane's last move commit.

## Collisions with parked branches

- `origin/wip/atomic-trap-holder-root-cutover`: its tip (`docs(perf):
  prioritize complete runtime operation costs`) is an ancestor of this branch.
  No unmerged commits are visible on that ref. The selected-arm work described
  in the C1 queue lives on `mizu/02-atomic-cutover`.
- `origin/mizu/02-atomic-cutover`: 68 commits on a base from 2026-08-23, which
  is 9,418 commits behind this branch. It touches every file group above:
  `run_loop/mod.rs`, `process_kernel.rs`, `resident_store.rs`,
  `dreamvm-process` `live_set.rs`, `pid_directory.rs` and `resident_ops.rs`,
  `dreamvm-interp` `lib.rs` and `dispatch/data.rs`, `dreamvm-term`
  `storage.rs`, and `dreamvm-bif-maps` (`construction.rs`, `iteration.rs`).
  Reviving it is a re-port regardless of these fixes. Two of its recorded
  defects bear directly on this record. Its arm decodes a module literal on
  every evaluation where the default arm memoizes, which is fix C's path. Its
  arm also deep-copies every compound BIF argument on every call, which would
  make finding (a) real for BIF arguments. A revival must carry fix C's
  inline reuse and the literal-argument and compound-argument rows from fix C
  test 1 as gates.

## Compatibility flags

- `statistics(context_switches)`: 42k against OTP's 1.6k on the orddict
  compile. Fixes A and B bring it to about 5k. The rest is the retry item.
- `process_info(reductions)` and `statistics(reductions)`: 24.5M against
  2.1M. Fixes B and C remove about 18M of that.
- `statistics(garbage_collection)`: 151 against OTP's 534 on the same compile.
  The collector runs on a different schedule. Not investigated here.
- None of these is an upstream OTP issue. Each is a DREAM divergence.
