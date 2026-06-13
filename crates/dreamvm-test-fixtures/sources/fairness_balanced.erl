%% Fairness oracle: the BALANCED workload (multi-scheduler M4).
%%
%% WHY THIS EXISTS: the deterministic real-`.beam` restatement of the M2
%% steal-on-idle redistribution + no-starvation gate. The oracle
%% (`dreamvm-sched/tests/fairness_oracle.rs`) spawns M identical instances of
%% `spin/1` ALL on scheduler 0, leaving the other N-1 schedulers idle, then
%% drives a real `SchedulerSet` of N real schedulers for a bounded number of
%% slots and asserts the three fairness properties over slot / reduction COUNTS
%% (never wall-clock):
%%
%%   1. Redistribution (liveness): every scheduler runs at least one process --
%%      the idle siblings steal the backlog off scheduler 0.
%%   2. No starvation (fairness bound): every one of the M processes makes
%%      progress (its reduction count strictly advances) within the window.
%%   3. No livelock (bounded migrations): the global migration count stays under
%%      a K*M ceiling (the anti-thrash guards prevent ping-pong).
%%
%% Pull-based steal-on-idle handles this topology (the idle consumers go idle
%% and steal), so it PASSES at M4 and gates M2. Contrast
%% `fairness_producer_consumer.erl`, which steal-only cannot balance.
%%
%% `spin/1` is a tight self-recursive countdown: a genuine `.beam`-shaped
%% CPU-bound process that stays runnable across many slots (it yields each slot
%% when its reduction budget is exhausted, then re-enqueues) and whose
%% `reductions` counter strictly advances every slot it runs -- exactly what the
%% redistribution + no-starvation assertions read. The count is large enough
%% that no instance exits during the bounded oracle window; the oracle drives a
%% fixed slot budget and reads the resulting per-process / per-scheduler
%% counters, so the test is structural and deterministic, not timing-dependent.
-module(fairness_balanced).
-export([spin/1]).

spin(0) -> done;
spin(N) when is_integer(N), N > 0 -> spin(N - 1).
