# FAIR native-resume (#25): budget yield without unwinding, 2026-07-10

Lane NR (wave-4 STRUCTURAL). The self-tail + recursion JIT regions now YIELD
their reduction budget WITHOUT unwinding the native -> interp -> scheduler stack
when the world is quiet: they re-arm `fcalls` and keep running native, consulting
a FAIR world-quiet gate before every refill. This removes the per-continuation-
slot `run_one` ctx REBUILD (~12% of fib, ~8% of callext) that lane Q / lane SEAM
sized, and replaces the UNFAIR env-gated `DREAM_JIT_FAST_RESUME` batch loops with
a fair, default-on version.

Base `46b09a51` (agent-slot-1, reset to main). Release build
(`cargo build --release -p dreamvm-cli`, `unsafe-jit` + `unsafe-arena` defaults,
`RUSTUP_TOOLCHAIN=1.94.0`). Counters `perf stat instructions:u`, interleaved A/B,
min of 5. Profiles `perf record -F 3999 -e cycles:u` + `perf report --no-children`.

## Result (instructions:u, interleaved A/B, min of 5)

| row         | base (ins)    | fair (ins)    | delta    | unfair ceiling | fairness cost |
| ----------- | ------------: | ------------: | -------: | -------------: | ------------: |
| callext 5e6 |   752,089,806 |   695,911,259 |  -7.47%  |     -9.0%      |   ~1.5pp      |
| fib 35      | 1,409,407,868 | 1,167,212,662 | -17.18%  |    -18.0%      |   ~0.8pp      |
| mutual 32   |   423,702,868 |   364,431,909 | -13.99%  |     (n/a)      |   --          |
| sieve 16000 |   842,147,724 |   842,176,663 |  +0.00%  |     ~0%        |   --          |
| ring 1e3x5e4|   609,957,506 |   610,099,964 |  +0.02%  |     ~0%        |   --          |
| pingpong 1e5|    17,710,023 |    17,721,482 |  +0.06%  |     ~0%        |   --          |

The unfair ceiling is lane SEAM's measured `DREAM_JIT_FAST_RESUME` flag
(`seam-native-resume-2026-07-10.md`: callext -9.0%, fib -18.0%). The fair version
captures ~83% of the callext ceiling and ~95% of the fib ceiling; the residual is
the honest cost of consulting the world-quiet gate per refill instead of looping
blind. `mutual` (recursion, no ceiling was flagged) posts a clean -14.0%.

Correctness (unchanged): callext 12500002500000, fib 9227465, mutual 2178309,
sieve byte-matches OTP (primes up to 16000), ring 50.

Neutral rows are load-bearing evidence, not filler: sieve is GC-bound post-#30 and
runs native-complete (no yield loop) so it neither wins nor regresses; ring /
pingpong are message-passing that goes through the process-aware path, which does
NOT batch (only the pure self-tail + recursion regions do). Their flatness is the
"no fairness regression on the workloads that need per-slot fairness most" proof.

## Where the win comes from (profiles, `--no-children`)

fib 38, base vs fair (lane SEAM baseline shares of the same rows in parens):

| symbol                          | fair share | base share |
| ------------------------------- | ---------: | ---------: |
| `jit_fib_1_fusedcall_0` (body)  |   82.29%   |   51.7%    |
| `execute_jit`                   |    7.23%   |    ~6%     |
| `resume_native_recursion`       |    2.45%   |    4.27%   |
| **`run_one` (ctx rebuild)**     | **absent** | **12.28%** |
| gate: `fast_resume_scheduler_quiet_erased` + `code_load_epoch` + `has_pending_module_traces` | ~0.6% | -- |

callext 20e6: `jit_run_2_1` 82.49% (base 72.20%); `try_call` 1.11% (base 2.79%);
`run_one_with_same_process_continuation` ABSENT (base 8.24%). The re-entry tax the
lane targeted is gone on both rows; the fairness gate it is replaced with costs
~0.6% (the profiled `fast_resume_scheduler_quiet_erased` + epoch read + trace
check). That ~0.6% IS the fib fairness cost made concrete.

## The mechanism: a split-fact world-quiet gate inverted into the region

The gate `Scheduler::fast_resume_world_quiet` lives in `dreamvm-sched`; the batch
loops live in `dreamvm-jit-cranelift` (a crate that sits BELOW sched and cannot
name it). The gate's facts are split by whether a running process's
`ProcessBifCtx` `&mut`-borrows them, so the region can read each soundly:

- **ctx-reachable** (`ProcessBifCtx::fast_resume_ctx_quiet`, in dreamvm-interp):
  due timer (`ProcessTable::has_due_timer`, the R2c deadline gate -- now shared
  with the scheduler gate), staged wakes (`pending_wakeups`), pending traps, port
  work, pending halt. Read THROUGH the ctx the interp already holds -- the single
  `&mut` owner, so no aliasing. A `None` ctx (bench / standalone) never batches.
- **observability + reload** (thread-locals + globals): the region reads
  `code_load_epoch()` for the reload epoch and the scheduler-installed
  observability facts via the probe below.
- **scheduler-only** (`FastResumeProbe`, defined in dreamvm-interp, implemented by
  dreamvm-sched): this worker's run queue (`pool.in_queue`), cross-scheduler
  inboxes (`sched_inbox_rx` / `dist_inbox_rx`), host-op routes, halt drain/cell,
  and the msacc / wall_time / system_profile / system_monitor observability
  atoms. These live in sched and are NOT `&mut`-aliased by the ctx, so the
  scheduler installs a type-erased `*const Scheduler` reader
  (`fast_resume_scheduler_quiet_erased`) at worker start (`install_vm_globals`)
  and clears it at worker stop (the `VmGlobalGuard` drop) -- the same lifetime as
  the other VM-global thread-locals.

The batch loop's continuation condition is `native_resume_world_quiet` =
`continuation_slots < 512` (burst cap, mirrors the scheduler's
`SAME_PROCESS_CONTINUATION_BURST`) AND `!native_stack_headroom_low()` (red zone)
AND `code_load_epoch() == epoch0` (reload) AND `ctx.fast_resume_ctx_quiet()` AND
`fast_resume_scheduler_quiet()` (the probe). Re-evaluated before EVERY `fcalls`
re-arm.

### Unsafe posture (ADR 0009)

The only `unsafe` is the raw-pointer deref of `*const Scheduler` in the sched-side
reader, gated behind the EXISTING `unsafe-jit` feature (default-on, ADR 0024) as
part of the JIT hook path. `dreamvm-interp` `forbid`s unsafe, so the probe type
there stores a plain `*const ()` + a SAFE `fn(*const()) -> bool` and never
dereferences; all unsafe is encapsulated in dreamvm-sched behind
`#[allow(unsafe_code)]` on three audited readers (`Pool::has_runnable_raw`,
`SchedulerIo::cross_sched_quiet_raw`, `fast_resume_scheduler_quiet_erased`), with
`[lints.rust] unsafe_code = "deny"` + `#![cfg_attr(not(feature = "unsafe-jit"),
forbid(unsafe_code))]` so the default build is byte-identical to the forbid
posture (mirrors dreamvm-gc / dreamvm-jit-cranelift). Soundness contract: the
pointer is worker-local (only the installing thread derefs it, only while blocked
in a native region), produced with `ptr::addr_of!` (a permissive raw, not
invalidated by intervening `&mut self`), and read exclusively through fields
DISJOINT from every borrow a slot holds -- `pool.in_queue` (disjoint from the
`&mut Task` in `pool.tasks`), the io receivers/routes/halt-drain (disjoint from
the ctx's `&mut port_table` / `&mut pending_halt`), and the shared `env` (never
`&mut`-aliased). Sibling schedulers touch only the stealable run-queue deque and
the MPSC inboxes, never the plain `in_queue` set the probe reads.

## The five hard constraints, each landed as a fixture

1. **PER-REFILL RE-CONSULT.** `native_resume_world_quiet` runs before every
   `fcalls` re-arm; nothing is snapshotted across refills. Gated by
   `dreamvm-jit-cranelift` `reduction_accounting` (5) -- the per-refill re-arm
   accounting is byte-exact -- and the probe tests below.
2. **OBSERVABILITY BAIL.** `fast_resume_scheduler_quiet_erased` returns false when
   any of msacc / wall_time / system_profile / system_monitor / module-trace is
   active, so a traced/profiled process takes the full unwind path where
   `run_one` emits the schedule events. Fixture:
   `native_resume_probe_tests::an_active_observer_breaks_the_batch`.
3. **RELOAD.** The loop consults `code_load_epoch()` per refill; a code load
   between refills forces the unwind. Gated by the (still green) JIT
   `callext_epoch_guard` (2) + the reload epoch read visible in the profile.
4. **RED ZONE.** `native_resume_world_quiet` honours `native_stack_headroom_low()`
   and the batch loops are FLAT (each re-entry is a fresh `execute_jit` at the
   SAME machine-stack depth -- recursion is carried in the parked continuation
   state, not the machine stack). The release `recursion_live` (1, sieve N=10000
   native-complete) + `recursion_fairness` (1) stay green.
5. **FAIRNESS.** Remaining-budget-only accounting; the R2 fixtures
   (`far_future_timer_allows_full_burst`,
   `due_timer_bounds_compute_to_one_slot_per_drive`,
   `receive_after_fires_on_time_under_a_hot_co_resident_loop`) +
   `recursion_fairness` + `reduction_accounting` all green (the scheduler gate now
   shares `ProcessTable::has_due_timer`, so the R2 timer fixtures gate the ctx
   half's due-timer term too).

### The NEW starvation fixture (the probe's own fairness risk)

`native_resume_probe_tests` (dreamvm-sched, `unsafe-jit`-gated) -- 5 tests:
`idle_worker_reports_quiet`, `cross_scheduler_wake_breaks_the_batch`,
`a_runnable_sibling_process_breaks_the_batch`, `an_armed_halt_breaks_the_batch`,
`an_active_observer_breaks_the_batch`. The cross-scheduler-wake case is the new
risk the probe introduces: a sibling delivering to this worker's `sched_inbox` is
a fact the running ctx CANNOT see; only the probe's `sched_inbox_rx.is_empty()`
catches it, and because the loop re-consults per refill the batch breaks within
one slot. **Removal trick (verified):** deleting the `sched_inbox_rx.is_empty()`
term from `SchedulerIo::cross_sched_quiet_raw` makes the probe report quiet with a
pending wake and `cross_scheduler_wake_breaks_the_batch` FAILS
(`test result: FAILED. 0 passed; 1 failed`); restored, it passes.

## Env-flag adjudication: DELETED

`DREAM_JIT_FAST_RESUME` and its `fast_resume_limit()` plumbing are the UNFAIR
predecessor of this lane -- two blind batch loops that never re-checked the world.
The fair default-on version supersedes them entirely, so per the stewardship
pre-1.0 "dead variants get deleted" rule the env flag + `fast_resume_limit()` are
REMOVED. No test rig still needs the blind flag: the ceiling it measured is
recorded in `seam-native-resume-2026-07-10.md`, and the fair-vs-base A/B above is
the only measurement this lane needs.

## Validation

`RUSTUP_TOOLCHAIN=1.94.0` green: `cargo fmt --check`; featureless clippy on
dreamvm-sched / -interp / -process (`-D warnings`); featureful clippy on
dreamvm-jit-cranelift / -sched (`--features unsafe-jit -D warnings`); both feature
configs BUILD. Suites: JIT `equivalence` (75), `reduction_accounting` (5),
`recursion_fairness` (1), `recursion_live` (1), `callext_epoch_guard` (2); sched
`native_resume_probe_tests` (5), `same_process_continuation_tests` (7). Release
correctness on every compute row unchanged.

## Integration risks + leads

- **Trait signature.** `LeafJitHook::try_call` / `resume_native_recursion` gained
  an `Option<&ProcessBifCtx>` param (threaded from `self.proc_ctx` at the interp
  call sites via a disjoint-field borrow). One test mock + five JIT test call
  sites updated. Additive; no behaviour change for a `None` ctx.
- **Feature wiring.** `dreamvm-sched` gained an `unsafe-jit` feature forwarding to
  `dreamvm-interp/unsafe-jit`; `dreamvm` and `dreamvm-cli` `unsafe-jit` now also
  enable `dreamvm-sched/unsafe-jit`. The default (non-JIT) build is unchanged.
- **Lead (not landed):** the process-aware region (`try_process_call` RunProcess
  path) does NOT batch -- it runs once. gen_server / ring hops are machinery-bound
  (lane Q / R2c), not re-entry-bound, so batching them is not the lever; if a
  daemon profile ever shows the process-aware re-entry dominating, the same probe
  applies there.
- **Lead (not landed):** the ctx-facts `Arc`-clone reduction (jit-reentry lead #2)
  is orthogonal and still open; the native-resume loop removes the re-entry, not
  the per-slot ctx build for the FIRST slot.
