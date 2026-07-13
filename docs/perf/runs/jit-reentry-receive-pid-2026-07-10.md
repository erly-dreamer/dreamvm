# JIT receive-helper pid borrow + region re-entry decomposition, 2026-07-10

Lane Q (wave 3). Two levers on the scheduler-seam / JIT-hook convergence:

1. **Item 1 (LANDED):** borrow the slot pid in the JIT receive/send helpers
   instead of cloning it -- the JIT-side twin of lane W's interpreter receive-op
   borrow discipline.
2. **Item 2 (LEAD, not implemented):** the JIT region RE-ENTRY cost (~16.6% of
   the callext row, ~26% of the fib row). The evidence points at the
   native-resume breakthrough as the honest structural end-state, so it is sized
   as a lead per the wave-3 breakthrough-watch, not implemented as a risky
   partial on the hottest path.

## Method

Release build (`cargo build --release -p dreamvm-cli`, `unsafe-jit` +
`unsafe-arena` defaults, `RUSTUP_TOOLCHAIN=1.94.0`) at
`$HOME/dream-slot-4-disk/release/dreamvm run <fixture> <mfa> <args>`. Base
`062dfa95` (main). The box was loaded (sibling lanes building), so
`instructions:u` is the load-robust signal (interleaved before/after, min of 5-8;
run-to-run spread verified < 0.05% on the compute rows); a first-cut +1.32% on
callext collapsed to +0.01% at 8 reps -- pure layout jitter. Profiles are
`perf record -F 3999 -e cycles:u --no-children`. Correctness verified each build:
callext -> 12500002500000, callext_bif -> [0], fib -> 9227465, mutual -> 2178309,
ring -> 50, gen_server -> 100000.

Rows: `jit_callext_a:run/2 5000000 0 --pa` (the 16.6% target, a tight
self-tail cross-module call loop), `callext_bif_loop:run/2 5000000 [0]` (control),
`fib:fib/1 35/38` + `rec_mutual:mf/1 32` (recursion), `ring:run/2 1000 50000`
(token hop), `ping_pong_bench:run/1 100000 --pa` (gen_server `$gen_call`).

## Item 1: borrow the slot pid in the JIT receive/send helpers (commit 28c0a2bf)

`process_jit_current_pid` cloned the current-process pid (a node-atom `Arc<str>`
bump + drop) on every call, and the hot JIT receive/send helpers each called it
once per op: `process_jit_loop_rec_peek` / `_loop_rec_end` / `_remove_message` /
`_wait` / `_send`, plus the `process_jit_context_admitted` admission check.

The slot pid lives at the ctx's `'a` data lifetime -- `ProcessBifCtx<'a>` holds
`current_process: Option<CurrentProcessSlot<'a>>` and `CurrentProcessSlot.pid` is
`&'a Pid`, pointing at the running pid the scheduler owns for the whole slot, NOT
inside the ctx struct. So the accessor now returns `&'a Pid`:

```rust
pub fn process_jit_current_pid<'a>(ctx: &ProcessBifCtx<'a>) -> Option<&'a Pid> {
    ctx.current_process.as_ref().map(|slot| slot.pid)
}
```

The returned reference is tied to `'a` (the data), not to the anonymous borrow of
`*ctx`, so it outlives every subsequent `&mut ctx` the helpers take
(`drain_signals`, `with_current_process`, `current_process_mut_or`,
`try_deliver_local_pid_user_fast`) and the per-op Arc traffic drops. This is why
lane W's note ("the borrow-shape trick does not directly apply") needed a
lifetime-widening on the return, not a disjoint-field split: the pid is not a
disjoint field of the ctx, it is `'a`-lifetime data the ctx references.

### Correctness

Behaviour-identical: same pid, same `&Pid` callees, only the Arc bump/drop
removed. Green: dreamvm-interp lib (469) incl. the process-jit fixture;
`nested_receive_saveptr` + `ref_reply_match` + `eep76_priority_msg` +
`kill_uncatchable_in_receive` + `oracle` (the receive-path differential suite);
dreamvm-jit-cranelift `equivalence` (interp-vs-JIT byte-match) +
`recursion_fairness` + `reduction_accounting` + `callext_epoch_guard`; dreamvm
`gen_server_format_status_2_probe` + `ets_foldl_receive_park`. `just gate` green.

### Measurement (instructions:u, min of 8, base vs item1)

| row        | base        | item1       | delta   |
| ---------- | ----------: | ----------: | ------: |
| gen_server |  10049094282| 10049017068 | -0.00%  |
| callext    |  752096767  | 752138985   | +0.01%  |
| ring       |  629486204  | 629668258   | +0.03%  |
| callext_bif|  597715216  | 597706670   | -0.00%  |
| fib        | 1408884486  | 1408864629  | -0.00%  |
| mutual     |  423505327  | 423529633   | +0.01%  |

**Neutral on every row, including gen_server -- the intended gauge.** The honest
read: the change removes real per-op Arc churn in the JIT receive helpers, but
the workload that exercises them (gen_server's `$gen_call` receive) is
machinery-dominated -- a hop is ~100K instructions (`$gen_call` build, monitor
lifecycle, `erlang:send/3` -> `deliver_send`, dispatch into the callee, reply,
demonitor), so removing ~4-8 instructions of Arc bump/drop per receive is far
below the noise floor. This is the same "gen_server hop is machinery-bound"
finding R2c and lane W reached from the send side.

KEPT anyway: it is correct, simpler, zero-risk, completes the borrow-not-clone
discipline on the JIT side, and composes -- once the `$gen_call` machinery cost
comes down, this saving becomes proportionally visible. But it is NOT the
"reachable gen_server-receive win" the item was framed as; the gen_server residual
lives in the machinery, not the pid clone.

## Item 2: JIT region RE-ENTRY -- LEAD (native-resume stub), not implemented

### The cost is real and GENERAL (not a callext artifact)

callext profile (40M iters, `--no-children`, epoch-shim already gone per lane J):

| symbol                                    | share |
| ----------------------------------------- | ----: |
| `jit_run_2_1` (the JIT body)              | 72.20%|
| `run_one_with_same_process_continuation`  |  8.24%|
| `try_call` (CraneliftLeafJit hook)        |  2.79%|
| `run_slot`                                |  1.68%|
| `execute_jit`                             |  1.59%|
| `try_jit_local_leaf`                      |  0.60%|
| `LocalKey::with` + `decode_operand` + `hash_one` + vec-drops + `code_load_epoch` + `local_pid_key` | ~1.7% |

Sum of the re-entry rows ~= 16.6%, matching lane J's lead. Critically, this is
NOT a synthetic-benchmark artifact -- **fib(38) pays MORE**: `run_one` 13.96% +
`run_slot` 6.34% + `execute_jit` 5.94% (+ try_call/try_jit_local_leaf below the
head). A real body-recursive workload re-enters even harder than the tight
callext loop, because its in-region compute between budget yields is smaller
relative to the fixed per-slot re-entry cost. The re-entry seam is a general
tax on every long-running compute process, and it is paid in production: both
`run_entry` (`dreamvm run`) and `run` (the daemon) drive
`run_one_with_same_process_continuation(true)`, so R2a's fast resume is engaged
and the continuation path is the hot loop at `+S N` too.

### Root cause: run_one rebuilds the full slot context every continuation slot

The dominant piece (`run_one` 8-14%) is NOT the drain block -- that
(`!continuation_slot`) is already skipped on continuation slots (the R2a/R2c
work). It is the PER-SLOT SLOT-CONTEXT REBUILD that runs unconditionally:

- a fresh `ProcessBifCtx` is constructed each slot with SEVERAL owned
  `Arc::clone`s (`ets_registry`, `code_server`, `code_path`,
  `persistent_term_table`) -- one atomic RMW pair each;
- `set_slot_pid_only(&state, Pid::new(erl_pid.clone()))` -- a per-slot pid clone
  (node-atom Arc) + `clear_slot_pid_only` after;
- `self.table.local_pid_key(&erl_pid)` -- a hashmap lookup (the `local_pid_key`
  0.19% row);
- a `SchedulerInfo` build (several `Relaxed` atomic loads);
- `fcalls` reset + `install_arena` + `arm_alloc_pressure_cap`.

Every one of these is INVARIANT across same-process continuation slots (same
pid, same env Arcs, module_table changes only on code load), yet is rebuilt each
budget yield -- because the ctx holds live `&mut self.table` / `&mut
self.io.port_table` / `mem::take`n scratch vecs that must be re-borrowed each
slot, and the budget yield unwinds the whole native -> interp (`run_slot` ->
`op_call` -> `try_jit_local_leaf` -> `try_call`) -> scheduler stack. The JIT side
adds `cache_key(module.name, func, arity)` + a HashMap `lookup` per re-entry
(`try_call`), plus re-decoding the resume instruction (`decode_operand`) and the
`native_stack_headroom_low()` guard.

### Adjudication of the brief's candidate shapes

- **(a) region-handle cache on the continuation/process slot.** Would remove
  only the `cache_key` + HashMap `lookup` in `try_call` (~1-1.5%); the
  unconditional `sync_epoch()` (reload observation) and
  `native_stack_headroom_low()` (stack-safety guard) in `try_call` cannot be
  cached away. It also overlaps the recursion-bounce lane (task #23), which hits
  the SAME `try_jit_local_leaf` -> `try_call` resolution per recursive call.
  Low reward, lane-boundary collision.
- **(b) fast re-entry variant of run_one that skips proven-invariant checks.**
  The R2 gate already proves queue-empty / world-quiet, but the checks that
  dominate run_one's self-time are NOT the ones the gate proves -- they are the
  ctx REBUILD (Arc clones, pid clone, `local_pid_key`, `SchedulerInfo`). Hoisting
  those out of the continuation loop requires converting `ProcessBifCtx`'s owned
  `Arc<...>` fields to borrowed `&Arc<...>` (a ~30-field API change touching
  every BIF consumer, since the ctx is what every process-aware BIF sees), or a
  persistent-ctx restructure that fights the `&mut self.table` re-borrow model.
  High risk / broad blast radius for the reward, and it still does not eliminate
  the unwind.
- **(c) both:** inherits both limitations. Neither shape removes the run_one
  rebuild, which is the dominant cost.

**Verdict: neither incremental shape is worth landing on the hottest,
most-tested function in the VM for a slice of the cost concentrated on the
compute rows.** They are recorded as fallbacks if the breakthrough lane stalls.

### The honest end-state: a JIT region that yields WITHOUT leaving native code

The structural fix is to NOT unwind on a budget yield when the world is quiet.
Today the region's reduction-budget check returns `JITFRAME_YIELD` / the interp
returns `Err(Yielded { resume_ip })`, and the process unwinds native -> interp ->
scheduler and re-enters through the full rebuild. The breakthrough:

The region's budget check branches, on exhaustion, to a **native-resume stub**
that (1) consults the R2 fast-resume gate -- the SAME `fast_resume_world_quiet`
predicate already computed (burst cap + halt + due-timer + staged wakes +
cross-scheduler inbox + I/O + observability), (2) if quiet and under the burst
cap, re-arms `fcalls` and loops back IN NATIVE CODE without leaving the region,
(3) unwinds to `run_one` only when there is real scheduler work or the burst cap
is hit. This eliminates the ENTIRE re-entry tax (all ~16.6% on callext, ~26% on
fib), not a slice, and it is the literal join of the two halves the wave has been
converging on: the R2 scheduler fast-resume seam and the JIT hook path. The
world-quiet gate that R2a/R2b/R2c built as a scheduler-side predicate becomes the
native region's loop-continuation condition.

### Correctness constraints for the breakthrough lane (design, not built)

1. **Fairness / reduction accounting unchanged.** The burst cap
   (`SAME_PROCESS_CONTINUATION_BURST = 512`) must still bound an uninterrupted
   native run, and the world-quiet re-check must happen at the SAME slot
   granularity -- the native loop must RE-CONSULT the gate on each budget refill,
   never snapshot it, so a timer that comes due or a wake that stages mid-run is
   serviced within one slot of its deadline (the exact property R2c's per-slot
   re-eval gives). A native loop that snapshotted "quiet" once and ran 512 slots
   blind would regress ticker/timer latency -- the same trap lane J flagged for
   batching the epoch read.
2. **Observability schedule-events must still fire at the same edges.** The O2
   `sched_trace` in/out hooks, `system_profile` runnable_procs/scheduler
   active/inactive, msacc state rolls, and scheduler_wall_time spans are emitted
   by `run_one` per NON-continuation slot today. A native-resume loop that never
   returns must EITHER surface these OR (simpler, safer) the world-quiet gate must
   bail to the normal unwinding path whenever ANY of them is active -- the gate
   already has an "observability" term; extend it so the fast native loop only
   runs when tracing/profiling/msacc are all off (the same admission
   `process_jit_context_admitted` already demands for the region body).
3. **Code-reload epoch observed.** The in-region per-`CallExt` epoch guard (lane
   J) already handles reload observation for cross-module calls; the native-resume
   loop must additionally re-check the world-quiet gate, which must include the
   module-table generation so a purge/reload lands the process back on the
   unwinding path. The `callext_epoch_guard` + `jit_reload_invalidation` +
   `dream_code_reload_diff` suites are the gates.
4. **Yield ABI + native-stack guard.** The stub must respect
   `native_stack_headroom_low()` -- a native-resume loop must not defeat the
   red-zone deopt that carries deep recursion onto the interpreter's heap stack
   (lane D / the sieve cliff). For a self-tail LOOP region (callext) the stack is
   flat, so this is a non-issue; for recursion (fib) the resume point is a
   call-out, and the interaction with the recursion-bounce lane (#23) must be
   designed jointly.

This is a substantial change (yield ABI, fairness accounting living in native
code, observability edges) that deserves its own lane and a short design note,
not a bolt-on. Recommended as the wave-4 structural item -- it is the single
largest remaining compute-path lever and it is GENERAL (recursion + loops +
daemon).

### Daemon note

The `dreamvm run` rows are N=1, but the same run_one rebuild is paid per
continuation slot at `+S N`. The daemon rig (task #15) is where the breakthrough's
production payoff would be quantified -- the process-row FAIL set (ring /
gen_server / sieve) moving under a real `+S cores` daemon.

## Validation

`RUSTUP_TOOLCHAIN=1.94.0 just gate` green. `cargo test --workspace --no-run`
compiles. Item 1's touched-crate suites (dreamvm-interp lib + receive-path
integration + dreamvm-jit-cranelift equivalence/recursion/reduction/epoch +
dreamvm gen_server/receive-park) all green. No new `.beam` fixtures needed --
every row is a committed fixture and the receive-path behaviours are covered by
existing differential fixtures.

## What is NOT done

- Item 2 is a lead only -- no scheduler-path code changed. The native-resume
  breakthrough is designed here but not built (per the breakthrough-watch).
- The incremental shapes (a)/(b) are adjudicated as low-value and NOT landed.

## Integration risks

- Item 1 touches `dreamvm-interp`'s process-JIT helpers (unsafe-jit gated). Zero
  behaviour change; the risk is nil beyond the receive-path suites already green.
- No overlap with the concurrently-running lanes' files EXCEPT the conceptual
  overlap between shape (a) and the recursion-bounce lane (#23) at
  `try_jit_local_leaf` -- flagged so the two are not double-implemented.

## Leads observed

1. **Native-resume stub (the Item-2 end-state above)** -- the largest remaining
   general compute-path lever; wave-4 structural lane.
2. **ProcessBifCtx owned-Arc fields -> borrows.** Independently of the
   breakthrough, converting the ctx's `Some(Arc::clone(...))` fields
   (`ets_registry`, `code_server`, `code_path`, `persistent_term_table`) to
   borrowed `&Arc` would drop 4 atomic RMW pairs per slot on EVERY process slot
   (not just continuation), across the whole VM. It is a mechanical but wide API
   change (every BIF consumer of the ctx); worth a scoped lane if the per-slot
   atomic traffic shows up in a daemon profile.
3. **`set_slot_pid_only` per-slot pid clone.** On a continuation slot the pid is
   invariant and nothing between slots reads `CURRENT_SLOT_PID`; bracketing the
   set/clear around the whole continuation RUN instead of each slot removes a pid
   clone + 2 atomic stores per slot and is arguably more accurate (the scheduler
   IS continuously executing that pid across the burst). Tiny, and subsumed by the
   breakthrough, but a clean standalone if wanted.
