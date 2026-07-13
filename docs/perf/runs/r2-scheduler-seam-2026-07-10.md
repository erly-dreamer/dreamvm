# R2 scheduler fast-resume seam: R2a + R2b (2026-07-10)

Lane B. Two levers on the scheduler fast-resume seam, both in
`dreamvm-sched/src/run_loop/mod.rs`, both default-on, both fairness-bounded:

- **R2a** same-process fast resume in the DEFAULT multi-scheduler config.
- **R2b** switch-to-receiver: run the woken process inline after a `receive`
  park.

## Hypotheses

- **R2a.** `can_continue_same_process_after_yield` (now `can_fast_resume_inline`)
  gated on `scheduler_count == 1`, a placeholder from the single-threaded era.
  So the same-process fast resume -- skip the park/enqueue/dequeue round-trip +
  the full pre-dispatch drain when the just-yielded process is still the best
  candidate -- fired only on the N=1 `dreamvm run`/`run_entry` path and was
  DISABLED in the N=cores daemon (the config real workloads run under). Relaxing
  the count gate to the already-present per-worker facts unlocks it at the
  default `+S N`.
- **R2b.** The ping-pong / ring token-hop steady state (A waits, B runs) never
  benefits from SAME-process continuation. The ideal is a direct SWITCH to the
  receiver on `Wait`: when a slot parks its process and wakes exactly one other
  process (the sole runnable one), run that receiver inline.

## What landed

### R2a (commit "R2a -- same-process fast resume ...")

Dropped the `scheduler_count() != 1 || online_scheduler_count() != 1` gate. The
predicate is a function of THIS worker's own `pool`/`table`/`io`: in the R6
runtime each `Scheduler` owns those outright and a sibling only reaches this
worker's processes through `io.sched_inbox_rx` (which the gate requires empty),
so "queue empty, nothing staged" is a per-worker fact independent of `+S N`. The
gate is re-checked at every slot boundary (including continuation slots), so
freshly-staged work stops the run within one slot. Every fairness guardrail is
unchanged.

### R2b (commit "R2b -- switch-to-receiver ...")

The message-wakeup drain counts the processes it woke (no per-wake pid clone --
the receiver's pid is recovered by `dequeue` at the loop tail). On a `Waiting`
result with exactly one message-wake, no signal-wake, and `runnable_count == 1`,
the loop tail checks the guardrails and, if they hold, pulls the receiver off
the run queue and re-enters it as the continuation process (set Running,
entry-cache verified current).

The shared fairness gate is split so the switch pays no queue churn when it
cannot fire:

- `can_fast_resume_inline` = `!has_runnable() && fast_resume_world_quiet()`
  (R2a uses this).
- `fast_resume_world_quiet` = burst cap + halt + timers + staged wakes +
  cross-scheduler inbox + I/O + observability (R2b checks this BEFORE dequeuing
  the receiver, since the receiver on the queue would make `has_runnable` true).

## Method

Focused counters, `perf stat -e instructions:u,cycles:u`, release build via
`$HOME/dream-slot-2-disk/release/dreamvm run <fixture> <mfa> <args>`. The box was
loaded (sibling lanes building), so `instructions:u` is the load-robust signal
(run-to-run spread < 0.01%); cycles are reported only as corroboration. Before =
base `0314d76c`; after = this branch. Row sizes from `scripts/perf-throughput.sh`.
Correctness verified each build: ring -> 50, ping_pong -> 10000, mutual ->
2178309.

## Results (instructions:u, median of 3)

| row (dreamvm run, N=1)     | before   | after    | delta   | verdict |
| ------------------------ | -------: | -------: | ------: | ------- |
| ring 1000 x 50000 hops   | 674.05M  | 645.2M   | -4.3%   | KEEP    |
| gen_server 10000 rounds  | 1120.5M  | 1121.9M  | +0.13%  | neutral |
| mutual mf(32)            | 426.09M  | 426.95M  | +0.20%  | neutral |

- **ring -4.3%** is the R2b win: every token hop is A-waits / B-runs, and the
  ring has a single token so exactly one process is runnable at a time -- the
  switch fires on every hop, eliminating the park/enqueue/dequeue round-trip and
  the full pre-dispatch drain across the 1000-process ring.
- **gen_server +0.13%** is within noise. The switch DECLINES here: `gen_server:call`
  waits in a `receive ... after Timeout`, so the caller's own timeout timer is
  armed and `fast_resume_world_quiet` (timer check) bails -- BEFORE the dequeue,
  after the gate split, so there is no queue churn. Net: R2b neither helps nor
  hurts gen_server. (First cut, which cloned the woken pid per wake and dequeued
  before the gate, measured +0.6%; the clone removal + gate split erased it.)
- **mutual +0.20%** is codegen jitter -- mutual is a single compute process that
  takes the same-process (Yielded) path and never reaches the R2b block, and R2a
  only SHORTENS its gate. Within the +/-0.13-0.44% layout band the
  CurrentProcessSlot run documented.

### R2a at N>1 is not measurable on `dreamvm run`

`dreamvm run` (`cmd_run` -> `Vm::run_scheduled` -> `Scheduler::new` -> `run_entry`)
is hardwired to a SINGLE scheduler, where same-process continuation was already
on. So the perf-harness rows do NOT exercise R2a's relaxation -- the harness
measures the N=1 fast path, not the N=cores daemon a user actually runs. R2a's
engagement at N>1 is pinned by an in-crate unit test instead: at
`set_scheduler_count(4)`, one `run_one_with_same_process_continuation` drive of a
quiet compute process runs ~512 reduction slots (the burst cap) rather than one
-- proving the fast resume is default-on at `+S N`. Before R2a that same drive
ran exactly one slot.

## Fairness (guardrail proofs)

Deterministic in-crate tests (`run_loop::same_process_continuation_tests`):

- `continuation_engages_at_default_multi_scheduler_count` -- R2a fires at N=4.
- `continuation_gate_honours_fairness_guardrails_at_multi_scheduler` -- the gate
  permits fast resume under quiescence and each guardrail (burst cap, armed
  timer) independently suppresses it.
- `armed_ticker_timer_bounds_compute_to_one_slot_per_drive` -- with a ticker's
  timer armed, one drive runs the compute loop for ~one slot (not the full
  burst), so the outer loop runs a normal slot and `expire_timers` fires the
  ticker on time.
- `switch_to_receiver_runs_woken_process_inline` (R2b) -- a send-then-park slot
  runs the woken receiver to completion in the SAME drive.
- `without_continuation_receiver_runs_on_the_next_drive` -- contrast on the
  continuation-disabled `run_one` path: the receiver runs only on a later drive.

The starvation guardrail is load-bearing, proven by removal: deleting the
`timers().has_scheduled_slots()` check makes the compute loop run the full ~512-
slot burst in one drive (measured 2,052,000 reductions), starving the ticker,
and both anti-starvation fixtures fail. Restored, all pass.

Suite status: `dreamvm-sched` lib 186, plus fairness_oracle /
fairness_redistribution_oracle / run_queue_oracle / steal_on_idle /
signal_message_arrival_order / signal_drain / signal_propagation_oracle /
monitor_link_signal_battery / demonitor_flush / cross_sched_bare_receive_wakeup /
cross_sched_signal_routing / migration_mailbox_strand / hibernate /
pending_trap_resume / schedulers_online_park / spawn_placement_* / wedge_sentinel /
async_io_delivery / halt_drain / shutdown_drain / serving_realthread_stress
(32s, the real-thread N>1 serving proof) / serving_resume_frame_snapshot /
alloc_pressure_oracle -- all green. `dreamvm` lib 114 + gen_server 5 + supervisor
+ phase6_3_liveview_mount + trapping-tail + ets_foldl_receive_park -- all green
(`--features unsafe-jit`). JIT `recursion_fairness` (1) + `reduction_accounting`
(5) green. `just gate` green.

## R2c (LANDED): deadline-aware timer guardrail

The R2a/R2b guardrail blocked fast resume whenever ANY timer was armed
(`timers().has_scheduled_slots()`). That is why the two workloads that most want
the seam did not cash in: they almost always have a FAR-FUTURE timer on the
wheel -- a `gen_server:call` caller's 5000 ms timeout, or (under a real daemon)
the net_kernel ticktime and other OTP service timers. So the switch always
declined for `gen_server:call`, and R2a never fired in the production daemon.

R2c blocks fast resume only when a timer is DUE (earliest wheel deadline
`<= now`), not merely armed. Because the gate is re-evaluated every fast-resume
slot, a timer that comes due mid-run is detected within one slot of its deadline
and serviced by the next normal slot's `expire_timers` -- the SAME
reduction-boundary granularity the strict check gave, minus the throttling of
far-future timers. Strictly better on both axes (throughput AND ticker latency),
and more OTP-faithful (OTP does not stall its fast paths because a far-future
timer exists).

Implementation:
- `dreamvm-timer`: `TimerWheel::peek_earliest_deadline()` -- O(1) immutable
  heap-root peek (does NOT pop tombstones, unlike `next_deadline`, so it stays
  `&self` and hot-path-cheap). A past-dated tombstone at the root at worst forces
  one normal slot whose `expire` sweeps it -- never a correctness issue, since
  `expire` fires only LIVE due timers. A cancelled FUTURE timer (a gen_server
  timeout cancelled on reply) reads correctly as not due.
- `dreamvm-sched`: `fast_resume_world_quiet` consults it and reads `now_ms()` (a
  vDSO monotonic read) ONLY when a timer is on THIS worker's wheel -- the
  timer-free hot path (ring) pays zero clock cost. Per-worker (the wheel is on
  `self.table`); a sibling's timers live on the sibling's wheel, and migration
  re-arms a process's receive timer on its destination wheel.

### R2c results (instructions:u, median of 3, base 0314d76c)

| row (dreamvm run, N=1)     | before   | R2b      | R2c      | R2c vs base |
| ------------------------ | -------: | -------: | -------: | ----------: |
| ring 1000 x 50000 hops   | 674.05M  | 645.2M   | 645.4M   | -4.3%       |
| gen_server 10000 rounds  | 1120.5M  | 1121.9M  | 1114.4M  | -0.54%      |
| mutual mf(32)            | 426.09M  | 426.95M  | 427.0M   | +0.22%      |

- **ring** is unchanged from R2b -- no timers on the wheel, so the deadline
  branch short-circuits at `peek_earliest_deadline() == None` with no clock read.
  This is the requirement-4 "no per-slot clock syscall on the hot path" proof.
- **gen_server** flips from R2b's +0.13% to **-0.54%**: the switch now fires past
  the caller's far-future 5 s timeout. The win is modest because a gen_server hop
  (~55K instructions: `$gen_call` build, monitor, dispatch, reply) dwarfs the
  saved scheduler round-trip -- unlike a bare ring hop (~13K), where the same
  saving is 4.3%. Still, R2c both removes the R2b decline-overhead AND turns the
  row net-positive.
- **mutual** unchanged (codegen jitter; the compute path never reaches the gate).

The bigger structural payoff -- R2a firing under a real, timer-bearing daemon --
is the same mechanism but is NOT visible on the N=1 `dreamvm run` rows.

### Fairness (R2c fixtures, each load-bearing by removal)

Verified by the removal trick:
- Reverting the check to `has_scheduled_slots()` (any armed timer blocks) FAILS
  `far_future_timer_allows_full_burst` and the gate's far-future assertion.
- Deleting the timer test entirely FAILS the gate's DUE-timer assertion.

Tests: the gate test now asserts far-future PERMITS + due SUPPRESSES;
`far_future_timer_allows_full_burst` (a 5 s-timeout waiter no longer throttles a
co-resident compute loop); `due_timer_bounds_compute_to_one_slot_per_drive` (a
due ticker serviced within slot granularity, not after the burst);
`receive_after_fires_on_time_under_a_hot_co_resident_loop` (a `receive ... after
20` fires with a <500 ms bound catching seconds-late/never-fires while a sibling
hot-loops; zero leg = a due timer, infinity leg = no timer). `dreamvm-timer` lib
18, `dreamvm-sched` lib 188, cross_sched_timer_access/delivery, hibernate,
halt/shutdown drain, schedulers_online_park, pending_trap_resume, `dreamvm` lib
114 + gen_server/supervisor/liveview -- all green. `just gate` green.

## Remaining follow-ups (not in this lane)

1. **Daemon measurement rig for R2a.** The `dreamvm run` harness is N=1, so R2a's
   real payoff (fast resume firing under `+S cores` with far-future service
   timers, now unblocked by R2c) is unmeasured. A daemon-based counter rig --
   `dreamvm daemon` running a compute/pingpong workload at `+S N` under
   `perf stat`, with the OTP-boot floor subtracted -- would quantify it. This is
   the honest next measurement, and it is what would show the process-row FAIL
   set actually moving in production.
2. **Burst-cap wall-clock horizon (second-order).** The burst cap bounds an
   uninterrupted chain to 512 slots. A due timer's service latency is already
   bounded to ~1 slot by the per-slot re-check, so this is not a concern at
   current sizes (512 tight hops << 1 ms); revisit only if a workload ever has
   very slow per-slot cost where 512 slots of wall time matters.
