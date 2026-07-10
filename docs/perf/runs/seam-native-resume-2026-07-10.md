# Native-resume seam: filter cap + budget-yield-without-unwind + deopt pool, 2026-07-10

Lane SEAM (wave-4b STRUCTURAL). Three items that reshape ONE seam
(`call_function` / `execute_jit` / `run_one`) and are designed together here
before any code lands:

- **#30** filter-shim cell-cap adjudication (the sieve residual).
- **#25** native-resume stub -- a budget yield that does NOT unwind the
  native -> interp -> scheduler stack when the world is quiet (the headline).
- **#29** deopt-path `ProcessImpl` pool (the non-tail self-call bounce residual).

Base `02628de3` (agent-slot-1, reset to main). Release build
(`cargo build --release -p dreamvm-cli`, `unsafe-jit` + `unsafe-arena`
defaults, `RUSTUP_TOOLCHAIN=1.94.0`). Counters are `perf stat instructions:u`
(deterministic; the load-robust signal on a busy box), interleaved A/B, min of
3-6; profiles are `perf record -F 3999 -e cycles:u --no-children`.

Baselines (min of 3, base `02628de3`):

| row        | base (ins)    |
| ---------- | ------------: |
| sieve 8000 |   350,430,933 |
| sieve 12000| 3,390,266,024 |
| sieve 16000| 4,086,414,949 |
| callext    |   761,934,636 |
| fib 35     | 1,408,883,902 |
| mutual 32  |   423,525,204 |

---

## Joint design note (written FIRST, per the lane brief)

### The one seam, three levers

Every long-running compute process in DREAM runs the same machine:

```
run_one (scheduler)                    <- per-slot ctx REBUILD  (#25 target)
  -> interp dispatch_loop
       -> op_call -> try_jit_local_leaf
            -> try_call / try_process_call (JIT hook)
                 -> execute_jit  (the native region)
                      -> shims (get_list, filter_rem_ne_zero, ...)  (#30 target)
                 <- Yielded / Unwound / Ran
       <- Err(Yielded|...) or Ok
  <- RunResult; loop rebuilds ctx and re-enters   (#25 target)
```

The three items sit at three depths of this ONE stack:

- **#30** is at the leaf (a shim). It is the smallest and fully self-contained;
  it neither needs nor blocks the others.
- **#25** is at the top (the `run_one` re-entry). It removes the whole
  `Yielded -> unwind -> rebuild -> re-enter` round-trip when the world is quiet.
- **#29** is at the deopt elbow (`call_function` per bounce level). It is only
  reachable on the NON-tail self-call deopt path, which #25 does NOT touch.

### The shared primitive the three converge on

All three are the same question asked at three granularities: **"may this
process keep doing native work, or must it yield to the world?"** Today that
question is answered ONLY by the reduction counter (`fcalls <= 0`) plus a full
unwind to `run_one`, which then consults the R2 world-quiet gate
(`fast_resume_world_quiet`) and either re-enters (rebuild) or reschedules.

The R2 lanes (B / R2a / R2b / R2c) already proved the *scheduler-side* half:
on a budget yield, `run_one` re-checks the world-quiet gate and, if quiet,
loops back WITHOUT the park/enqueue/dequeue round-trip. What R2 did NOT remove
is the **per-continuation-slot ctx rebuild** at the top of that loop (the
`ProcessBifCtx` construction + `Arc::clone`s + `set_slot_pid` + `SchedulerInfo`
+ `install_arena` + `arm_alloc_pressure_cap`), which the jit-reentry profile
measures at ~16.6% of callext and ~26% of fib.

**#25 is the JIT-side half of the same seam**: consult the world-quiet gate
from INSIDE the native region and, if quiet, re-arm `fcalls` and keep running
native -- never unwinding, so never rebuilding. The gate the scheduler built as
a predicate over its own state becomes the native region's loop-continuation
condition. This is the literal join of the two halves the whole
scheduler/JIT program has been converging on.

**#30 is the SAME primitive at the shim granularity**: the filter shim is a
native region that, today, has no "may I keep going?" check at all -- it runs
the whole list in one shot, or (over a cap) bails. Under the seam framing it is
a native-resume participant too: process a chunk, ask "may I keep going?", loop
or yield.

### Root cause the joint framing exposes (measured, not assumed)

The sieve residual is NOT primarily a per-step re-scan. The dominant cost is a
**permanent demotion cascade**: the first candidate list longer than the 8192
cap makes `shim_filter_rem_ne_zero` return `JITFRAME_DEOPT`; the helper re-runs
interpreted; its recursive steps re-enter `try_call`, each re-running the shim
over the remaining list and deopting again; after `JIT_DEOPT_DEMOTE_THRESHOLD`
(16) deopts the helper is marked `interpreter_only` -- **permanently, for every
subsequent filter call in the run**, including the many SHORT lists that would
have run native. That is why the per-prime cost jumps ~7x between sieve 8000
(every list <= 8192, never demotes: 350M / 1007 primes = 348K ins/prime) and
sieve 12000 (first list > 8192, helper demoted, ALL filtering interpreted
thereafter: 3.39B / 1438 = 2.36M ins/prime).

So the fix is not "re-scan less"; it is **do not deopt-and-demote the helper on
a merely-long (but well-typed) list.** Process the list natively to completion.

### The fairness tension the joint framing resolves honestly

"Chunked filtering that stays native and keeps the fairness bound" and "remove
the deopt cliff" cannot BOTH be fully satisfied without resumability. The
reason: the only way to bound uninterrupted work to one slot (~4096 reductions,
OTP's granularity) AND handle an arbitrarily long list without throwing work
away is to YIELD mid-list and RESUME where you left off. A shim that yields
mid-list needs exactly #25's native-resume machinery (save position, re-arm,
resume). So:

- The **fully per-slot-fair, fully-general** filter is a native-resume
  participant -- it belongs to #25's machinery and is folded into it below.
- The **standalone #30** (landed now, ahead of #25) takes the honest
  intermediate: raise the hard cap to a fairness *backstop* well above every
  sieve target, so the common case runs native to completion (no deopt, no
  demote), and a genuinely pathological list (> backstop) still bounds
  uninterrupted work and falls to the interpreter's own per-reduction yields
  via the existing demote-after-16. The bounded fairness cost for long list
  comprehensions (uninterrupted scan up to the backstop instead of ~4096) is
  documented, not hidden, and is retired by the #25 resumable-filter follow-on.

This is the adjudication the brief asked for: **chunked-with-yield is right, but
it IS #25; the standalone #30 is a cap raise to a fairness backstop.**

---

## Piece #30: filter-shim cell cap (LANDED -- see results below)

(Design captured above; implementation + counters in the "#30 results"
section.)

## Piece #25: native-resume stub (design + feasibility)

### What unwinds today, and the cost

On a self-tail loop budget yield the region returns `JITFRAME_YIELD` ->
`LeafJitOutcome::Yielded` -> `Err(InterpError::Yielded { resume_ip })`, which
unwinds `execute_jit` -> `run_slot` -> `op_call` -> `try_call` -> the scheduler,
and `run_one` re-enters through the full per-slot ctx REBUILD. The loop STATE
survives in the process X-register bank (the frame reuses it), so the ONLY thing
the round-trip buys is the world-quiet re-check -- which is cheap. Everything
else (rebuild) is pure tax.

There is already a switch for the no-check version: the env-gated
`DREAM_JIT_FAST_RESUME` loop in `try_call` (compiler.rs ~12060) batches
`Yielded` outcomes by blindly re-arming `fcalls` and re-entering `execute_jit`
`N` times without returning to the scheduler. It is default-OFF precisely
because it is UNFAIR (it never re-checks the world). #25 = make that loop
default-ON by replacing "blindly loop N times" with "consult the world-quiet
gate each refill."

### The architectural crux: reaching the gate from the region

`fast_resume_world_quiet` lives in `dreamvm-sched`; the fast-resume loop lives
in `dreamvm-jit-cranelift::try_call`, which `dreamvm-sched` does not even name
(sched drives the JIT only through the interp `LeafJitHook`). The gate reads
scheduler-worker-LOCAL state: `self.pool` (run queue), `self.io.sched_inbox_rx`
/ `dist_inbox_rx` / `rust_hosts` / `apply_result_routes`, `self.table.timers()`
+ `pending_wakeups`, and `self.env.*` (mostly already thread-local via
`install_vm_globals`). The JIT crate cannot depend on sched. So the gate must be
INVERTED into the region via a probe the scheduler installs.

Decomposition of the gate's facts by reachability from a running region:

- **Already thread-local** (installed by `install_vm_globals`): vm_registries
  (msacc / wall_time / system_profile / system_monitor), socket_delivery
  registry, inet_async_inbox, os_signal_inbox, module traces, native callback
  handle. A region can read these today.
- **On the `ProcessBifCtx`** (the process-aware path only): `table` (hence
  `timers().peek_earliest_deadline()` and `pending_wakeups`), `port_table`,
  `halt_request`, and the slot's `wakeups` / `signal_wakeups` (which is the
  "did THIS burst make local work runnable?" signal -- more precise than
  `pool.has_runnable()`, because a region's sends/spawns stage here, not on the
  queue).
- **Reachable ONLY through the scheduler**: `self.pool` (the run queue as it
  stood at region entry) and the `self.io` crossbeam receivers
  (`sched_inbox_rx`, `dist_inbox_rx`, `rust_hosts`, `apply_result_routes`).
  A pure self-tail loop (callext) CANNOT make its own worker's run queue gain
  work (it has no sends/spawns), so `pool.has_runnable()` is a FIXED-at-entry
  snapshot for it; the receivers, however, are fed by sibling threads mid-run
  and MUST be re-checked live.

**Design: a thread-local `FastResumeProbe`.** The scheduler, once per outer loop
(alongside `install_vm_globals`), installs a thread-local probe that closes over
raw pointers to THIS worker's `pool` + `io` receivers + a `continuation_slots`
cell, and exposes `fn world_quiet(&self, extra_cells_charged) -> bool`. The
region's budget-exhaustion stub calls a shim that (1) reads the ctx-reachable +
thread-local facts, (2) invokes the probe for the pool/receiver facts, (3)
returns continue/yield. The raw-pointer read is sound: the worker thread is
single-threaded and BLOCKED in the region while the probe reads its own
immutable queue/receiver state; the receivers are MPSC and safe to `is_empty()`
concurrently. This is the "substantial change (yield ABI, fairness accounting in
native code, observability edges)" lane Q flagged, and it is the honest cost of
the headline.

### The four constraints (lane Q), mapped to the design

1. **Fairness / reduction accounting unchanged.** Re-consult the gate on EACH
   `fcalls` refill (never snapshot); re-arm `fcalls = min(remaining_burst,
   SLOT_BUDGET)` and increment `continuation_slots`; bail at
   `continuation_slots >= SAME_PROCESS_CONTINUATION_BURST` (512). This gives the
   exact per-slot granularity R2c's per-slot re-eval gives -- a due timer or
   staged wake is serviced within one slot of its deadline. The
   `reduction_accounting` + `recursion_fairness` + R2 fairness fixtures gate it.
2. **Observability edges.** The probe's `world_quiet` returns FALSE whenever any
   of msacc / wall_time / system_profile / system_monitor / tracing / breakpoint
   / call-profile is active (the gate already has these terms; the region's
   admission `process_jit_context_admitted` already demands trace/profile OFF).
   So the native-resume loop runs ONLY when no observer needs the per-slot
   schedule events, and every traced/profiled process takes the normal
   unwinding path where `run_one` emits the sched_trace / system_profile /
   msacc / scheduler_wall_time edges exactly as today. Gates: the O2
   sched-observability suites.
3. **Code-reload epoch.** The in-region per-`CallExt` epoch guard (lane J)
   already forces reload observation for cross-module calls. The native-resume
   loop must ADDITIONALLY include the module-table generation in the world-quiet
   consult so a purge/reload between refills lands the process on the unwinding
   path (where the cache is re-synced). Gates: `callext_epoch_guard` +
   `jit_reload_invalidation` + `dream_code_reload_diff`.
4. **Yield ABI + native-stack guard.** The stub must honour
   `native_stack_headroom_low()` so a native-resume loop never defeats the
   red-zone deopt that carries deep recursion onto the interpreter heap stack.
   For a self-tail LOOP region (callext) the stack is flat -- a non-issue. For
   RECURSION (fib) the resume point is a call-out and the stack is NOT flat;
   the resume interacts with the recursion-bounce (#23/#22) machinery and must
   be designed jointly -- see "recursion split" below.

### The self-tail vs recursion split (what #25 lands vs sizes)

- **Self-tail loops (callext, counting loops)**: the clean case. Loop state is
  in the X bank, the stack is flat, the region already emits `JITFRAME_YIELD`
  and reuses the frame on re-entry. #25's stub is a direct fit here: at the
  `JITFRAME_YIELD` decision, call the probe; continue-native or yield. This is
  the increment to LAND first and measure against the callext row.
- **Body recursion (fib, mutual)**: the resume point is a call-out on a
  non-flat native stack (the recursion burst already unwinds every 4096
  reductions by design, to BOUND the machine-stack depth). A native-resume loop
  that skipped that unwind would let the machine stack grow unbounded -- it
  fights the very mechanism that keeps deep recursion safe. So fib's re-entry
  cost is NOT removed by the self-tail stub; it needs the region to own its
  reduction accounting across a bounded-depth re-entry, which is the
  next-honest-step (sized, not built -- see below).

### Landing plan for #25

Prove the win is real and reachable; specify the sound probe injection fully;
then adjudicate land-vs-size against the hot-path risk and the R2 fairness bar.
The results section records the outcome with evidence (SIZED -- dedicated lane),
per breakthrough-watch.

## Piece #29: deopt-path ProcessImpl pool (adjudication)

#25 removes the budget-YIELD re-entry (the self-tail loop stops unwinding). It
does NOT touch the DEOPT bounce: a non-tail self-`Call` that cannot lower
natively runs the compiled body up to the call, DEOPTS, and re-runs the whole
function via `call_function`, which builds a FRESH single-call `ProcessImpl`
(x-reg bank, mailbox, heap arena) per bounce LEVEL. Lane N (#23) already killed
the per-level `DreamModule::clone` on this path but explicitly left the
`ProcessImpl` build standing. So #29 is NOT obsoleted by #25 -- different path.

Whether #29 is obsoleted by #30/#22 (the sieve native-recursion mode) is the
real question: if the sieve shape now runs the fused native recursion (no
`call_function` bounce), the bounce may only survive on shapes the fused path
still rejects. Adjudicated with evidence in the results section (measure whether
sieve still reaches `call_function` after #30, and whether any committed row
exercises the bounce at depth).

---

## #30 results (LANDED)

Change: `shim_filter_rem_ne_zero`'s hard 8192 cap becomes an env-configurable
fairness backstop `filter_rem_ne_zero_max_cells()` (default 65536, above every
sieve target). The body is factored into `filter_rem_ne_zero_inner(.., max_cells)`
so the `extern "C"` shim delegates and the cap path stays unit-testable.

Counters (`instructions:u`, interleaved A/B, min of 4):

| row        | base (ins)    | after (ins)   | delta    |
| ---------- | ------------: | ------------: | -------: |
| sieve 8000 |   350,429,430 |   350,623,777 |  +0.06%  |
| sieve 12000| 3,390,274,546 |   568,006,956 | -83.25%  |
| sieve 16000| 4,086,417,807 |   852,504,343 | -79.14%  |
| callext    |   761,947,852 |   752,013,736 |  -1.30%  |
| fib 35     | 1,408,917,043 | 1,408,857,719 |  -0.00%  |
| mutual 32  |   423,580,345 |   423,538,355 |  -0.01%  |

Correctness: sieve byte-matches OTP at N=8000 / 16000 (1007 / 1862 primes);
callext 12500002500000, fib 9227465, mutual 2178309 -- all unchanged.

Interpretation: **the win is the removed demote cascade, not less re-scanning.**
sieve 8000 (every candidate list <= 8192, never deopted) is untouched (+0.06%).
sieve 12000/16000 (first list > 8192) collapse ~5-6x because the helper no
longer deopts -> demotes -> forces ALL subsequent filtering interpreted; it now
filters every list native. The residual (852M at N=16000 vs the ~350M native
floor at N=8000, primes-scaled ~650M) is the honest native cost of the longer
lists, not the pathology. The controls are neutral: callext / fib / mutual do
not touch the filter shim, so their deltas are layout jitter (callext's -1.30%
is within the +/-1.3% band the jit-reentry lane documented for that row).

Fairness statement (honest): a single filter call now scans up to the backstop
(65536) cells uninterrupted before deopting, vs the old 8192. It charges honest
reductions for every cell, so the enclosing region yields right after; the cost
is bounded call LATENCY, not starvation, and it is env-tunable. The old 8192 cap
was strictly worse -- it scanned 8192 cells AND threw them away AND demoted. The
per-slot-fair, arbitrarily-long resumable filter (yield mid-list) is the #25
follow-on. `DREAM_JIT_FILTER_MAX_CELLS` lets a fairness-sensitive deployment
lower the bound or a big-list workload raise it.

Gates: `dreamvm-jit-cranelift --features unsafe-jit` lib filter_rem (3, +1
backstop-deopt), equivalence (75), reduction_accounting (5), recursion_fairness
(1), recursion_live (1, now driving sieve N=10000 > old cap under the live hook
-- native-complete byte-match), compile_and_run (46), callext_epoch_guard (2) --
all green.

## #25 results (SIZED, not bolted on -- rationale below)

### The win is real and reachable (empirical proof)

The blind, env-gated `DREAM_JIT_FAST_RESUME` IS the native-resume mechanism
already: two loops re-arm `fcalls = jit_recursion_burst()` and re-enter
`execute_jit` without returning to `run_one` -- the self-tail loop in `try_call`
(compiler.rs ~12082) and the recursion resume in `resume_native_recursion`
(~12303). Both default OFF because they never re-check the world (unfair).
Flipping the knob quantifies the ceiling the FAIR version reaches
(`instructions:u`, min of 3):

| row     | FR=0 (ins)    | FR=64 (ins)   | delta   |
| ------- | ------------: | ------------: | ------: |
| callext |   761,972,030 |   693,569,925 |  -9.0%  |
| fib 35  | 1,408,908,286 | 1,158,610,753 | -18.0%  |
| tailchain (1e8) | 1,871,322,547 | 1,871,374,696 | ~0% (already native, no yield-loop) |

Profiles corroborate the target: the `run_one` re-entry row is 6.79% of callext
and **12.28% of fib** (fib pays more -- its in-region compute between yields is
smaller relative to the fixed rebuild), plus `try_call` 2.18% and
`resume_native_recursion` 4.27% on fib. This is the run_one per-continuation-slot
ctx REBUILD (the `ProcessBifCtx` construction + owned `Arc::clone`s + slot pid
clone + `SchedulerInfo` + `install_arena` + `arm_alloc_pressure_cap`), which the
region unwinds to and rebuilds on every budget yield. fib's re-entry is the
bigger prize (-18%) but it is on the recursion resume path, not the flat
self-tail path -- see the split below.

### The fair implementation: a sound split-fact probe (fully specified)

Making the two batch loops default-ON and FAIR = replacing "loop while
`iterations < fast_limit`" with "loop while the world is quiet", re-consulting
per refill. The gate (`fast_resume_world_quiet`) lives in `dreamvm-sched`; the
batch loops live in `dreamvm-jit-cranelift::{try_call, resume_native_recursion}`,
which sched only reaches through the interp `LeafJitHook`. So the gate must be
INVERTED into the region. There is NO published world-quiet signal to consume
(the scheduler evaluates the gate live each call) -- confirmed by grep. The
sound design splits the gate's facts by who can read them WITHOUT aliasing the
`&mut self.table` the interp already holds through the ctx:

- **ctx-reachable (the interp already holds `&mut ctx.table` etc)**: due-timer
  (`ctx.table.timers().peek_earliest_deadline() <= now`), `pending_wakeups`,
  `port_table`, `halt_request`, and this burst's staged `ctx.wakeups` /
  `signal_wakeups` (the "did I make local work runnable?" signal). Thread the
  ctx into the batch loop and read these directly -- SAFE (single &mut holder).
- **thread-local (already installed by `install_vm_globals`)**: observability
  (msacc / wall_time / system_profile / system_monitor via
  `dreamvm_bif_erlang` current-vm), socket_delivery, inet_async_inbox,
  os_signal, module traces. Read via the existing thread-locals -- SAFE.
- **scheduler-only, NOT aliased by the ctx**: `self.pool` (run queue) and the
  `self.io` crossbeam receivers (`sched_inbox_rx`, `dist_inbox_rx`, `rust_hosts`,
  `apply_result_routes`). Expose via a NEW thread-local `FastResumeProbe`
  (defined in `dreamvm-interp`, the crate below both, mirroring the
  `LEAF_JIT_FACTORY` pattern; implemented by `dreamvm-sched`, holding raw
  pointers to its own `pool` + `io` receivers; installed in `run_one` before the
  dispatch, cleared after). The reads are `has_runnable()` / `is_empty()` --
  immutable, single-threaded on the worker (which is BLOCKED in the region), and
  the receivers are MPSC-safe to probe concurrently. SAFE precisely because
  these fields are NOT the ones the ctx borrows.

The four constraints map cleanly: (1) re-consult per `fcalls` refill, re-arm to
`min(remaining, SLOT_BUDGET)`, bail at `continuation_slots >= 512`; (2)
`world_quiet` returns false whenever any observer is active, so the loop only
runs when `run_one` would emit no schedule events anyway; (3) include the
module-table generation in the consult so a reload between refills unwinds; (4)
honour `native_stack_headroom_low()` -- trivial for the flat self-tail loop, and
for the recursion resume the burst already bounds machine-stack depth, so the
resume must keep the per-burst unwind (it may skip the run_one rebuild, not the
stack-bounding unwind) -- this is the recursion split.

### Disposition: SIZE, do not bolt on (per breakthrough-watch)

This is an unsafe, cross-crate injection of scheduler-worker-local state into the
two batch loops on the **hottest, most-tested function in the VM**, gated by the
full R2 fairness battery (`reduction_accounting`, `recursion_fairness`, the R2
starvation/ticker fixtures, `callext_epoch_guard`, `jit_reload_invalidation`, the
O2 sched-observability suites). Lane Q's design input said verbatim it "deserves
its own lane and a short design note, not a bolt-on." The honest call, given (a)
this lane already banked its headline throughput win in #30 (sieve -79%), (b) the
fair version has no small safe subset (any batch without a per-refill re-check
violates the R2 per-slot fairness bar the lanes established -- proven by the
absence of any published signal and the ctx-aliasing hazard on the timer wheel),
and (c) the recursion-resume half additionally needs the region to own its
reduction accounting across the bounded-depth unwind: **size it precisely (done
above) and hand it to a dedicated lane, do not rush it onto the hot path inside
a multi-item lane.** The next-honest-step BEYOND the self-tail stub -- the
recursion region owning its own reduction accounting so fib's -18% is captured
without fighting the stack-bounding unwind -- is the structural end-state to
size in that lane.

### Leads recorded (safe, in-crate, NOT landed here to keep the seam clean)

- **`set_slot_pid_only` per continuation slot** (jit-reentry lead #3): bracket
  the set/clear around the whole continuation RUN, not each slot -- removes a pid
  clone + 2 atomic stores per continuation slot. Small; touches I/O pid
  attribution, so it wants its own focused change + attribution test, not a
  drive-by here.
- **ctx owned-`Arc` fields -> borrows** (jit-reentry lead #2): drops 4 atomic RMW
  pairs per slot on EVERY process slot, but is a ~30-field API change touching
  every BIF consumer. Wide; its own lane.

## #29 adjudication: SKIP, obsoleted for the current corpus (evidence)

#25 removes the budget-YIELD re-entry; it does NOT touch the DEOPT bounce (the
non-tail self-`Call` that re-runs via `call_function`, building a fresh
`ProcessImpl` per level). So #25 does not obsolete #29. But **#30 + #22 do, for
every committed compute row**:

- **sieve 16000, post-#30 profile**: top rows are `shim_filter_rem_ne_zero`
  (14.6%), `Region::bump` (11.8%), GC (`reclaim_dead` 10.1%, `evacuate_word`
  5.2%, `cheney_collect_regions` 3.3%), `tagged::view` (7.8%), `Term::drop`
  (4.6%). `call_function` / `ProcessImpl` / `Dispatcher::new` are ABSENT. Before
  #30 the first > 8192 filter deopted the helper into the interpreter; that was
  the path lane N measured the module-clone on. #30 makes the filter run
  native-complete, so sieve no longer reaches `call_function` at all.
- **fib 35 profile**: `jit_fib_1_fusedcall_0` (51.7%) + `resume_native_recursion`
  (4.3%) + `run_one` (12.3%). No `call_function`.
- **mutual 32 profile**: `jit_mf_1_fusedbody_0` (28.0%) + `run_one` (13.3%). No
  `call_function`.

fib/mutual run the FUSED native recursion (they reconstruct the interp stack via
`resume_native_recursion`, never `call_function`), and sieve now filters native.
So no committed row exercises the deopt `ProcessImpl` bounce at depth -- pooling
it would optimise a path the current corpus does not reach, i.e. building for the
task list with no gauge. Per the brief ("if the stub or #30 obsoletes this, say
so with evidence and skip"): **SKIP.**

CONTINGENT lead: the bounce survives only on shapes the fused native recursion
REJECTS (a leaf same-module non-tail self-`Call` that deopts). If a future
admission-generalization lane (#45 recursion admission W3) admits more shapes,
some rejected ones may fall back to the `call_function` bounce and give #29 a
real gauge. Re-open #29 THEN, with the corpus that exercises it -- not before.
