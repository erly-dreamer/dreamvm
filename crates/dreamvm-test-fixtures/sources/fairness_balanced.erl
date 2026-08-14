%% Historical balanced scheduler workload.
%%
%% This fixture supplied the real `.beam` workload for the retired
%% steal-on-idle redistribution experiment. No current test treats it as a
%% movement oracle. It remains useful as a deterministic CPU-bound workload for
%% future owner-granted transfer research and ordinary reduction accounting.
%%
%% `spin/1` is a tight self-recursive countdown: a genuine `.beam`-shaped
%% CPU-bound process that stays runnable across many slots (it yields each slot
%% when its reduction budget is exhausted, then re-enqueues) and whose
%% `reductions` counter strictly advances every slot it runs, exactly what the
%% reduction counters read. The count is large enough that an instance remains
%% runnable across a bounded observation window.
-module(fairness_balanced).
-export([spin/1]).

spin(0) -> done;
spin(N) when is_integer(N), N > 0 -> spin(N - 1).
