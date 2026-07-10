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
  candidate -- fired only on the N=1 `dream run`/`run_entry` path and was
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

| row (dream run, N=1)     | before   | after    | delta   | verdict |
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

### R2a at N>1 is not measurable on `dream run`

`dream run` (`cmd_run` -> `Vm::run_scheduled` -> `Scheduler::new` -> `run_entry`)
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

## LEAD (breakthrough watch): make the timer guardrail deadline-AWARE

The single change that would unlock the rest of the process-row FAIL set, and
the reason both gen_server (here) AND R2a-under-a-real-daemon do not yet cash in:

The guardrail blocks fast resume whenever ANY timer is armed
(`timers().has_scheduled_slots()`). But the two workloads that most want the seam
almost always have a FAR-FUTURE timer sitting on the wheel:

- `gen_server:call` arms a 5000 ms timeout timer for the whole exchange; the
  reply lands in microseconds, but the strict check declines the switch the
  entire time.
- A real daemon always has service timers armed (net_kernel ticktime, OTP
  timers), so a compute process co-resident with them never fast-resumes even
  though those timers are seconds away.

Refinement: block only when a timer is DUE, i.e.
`next_timer_deadline().is_some_and(|d| d <= now_ms())`, instead of "any timer
armed". Because the gate is re-evaluated every fast-resume slot, a timer that
becomes due mid-chain is detected within one slot of its deadline and serviced by
the next normal slot's `expire_timers` -- so a ticker is still serviced within
~1-2 reduction slots (tens of microseconds) of its deadline, the SAME
reduction-boundary granularity the strict check delivers, while a far-future
timeout no longer throttles the hot path. This is strictly better on both axes
(throughput AND ticker latency) and is arguably more OTP-faithful (OTP does not
stall its fast paths because a far-future timer exists).

Why it is a follow-up, not folded in here: it changes the SHARED gate's
semantics for both R2a and R2b (the brief scoped R2b as "same guardrails"), it
requires flipping the fairness fixtures from "far-future timer suppresses" to
"only a DUE timer suppresses" (+ a horizon starvation fixture: a ticker with a
near/at deadline must still not be starved), and its real payoff -- R2a firing
under the production daemon -- needs a daemon-based (not `dream run`)
measurement rig that does not exist yet. Recommend it as R2c.

Second-order note once R2c lands: the burst cap bounds an uninterrupted chain to
512 slots. With the horizon a ping-pong could chain up to that cap between normal
slots; if a due timer's service latency ever matters more than throughput,
consider capping the chain by a wall-clock horizon rather than slot count. Not a
concern at current sizes (512 tight hops << 1 ms).
