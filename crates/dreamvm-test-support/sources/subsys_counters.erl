%% subsys_counters: one-owner concurrent counters:add stress for the rig.
%%
%% `Workers` processes each perform `PerWorker` counters:add/3 against the
%% SAME index of one write_concurrency counter array. This is the LiveView-diff
%% shape for section A flags (all ops SeqCst, no distinct write_concurrency
%% backend). Ordinary BEAM births select currently online scheduler homes.
%% Compare +S1 and +S4 with the same input and establish actual placement and
%% useful CPU/time scaling before claiming cross-owner contention benefits.
%%
%% Sum = Workers * PerWorker exactly, so the answer {Workers, PerWorker, Sum}
%% is a deterministic differential and a lost-update check in one.
-module(subsys_counters).
-export([run/2]).

run(Workers, PerWorker) ->
    Ref = counters:new(1, [write_concurrency]),
    Self = self(),
    Pids = [spawn_link(fun() ->
                               add_loop(Ref, PerWorker),
                               Self ! {done, self()}
                           end) || _ <- lists:seq(1, Workers)],
    %% One completion from each distinct worker.
    _ = [receive {done, Pid} -> ok end || Pid <- Pids],
    Sum = counters:get(Ref, 1),
    {Workers, PerWorker, Sum}.

add_loop(_Ref, 0) ->
    ok;
add_loop(Ref, K) ->
    counters:add(Ref, 1, 1),
    add_loop(Ref, K - 1).
