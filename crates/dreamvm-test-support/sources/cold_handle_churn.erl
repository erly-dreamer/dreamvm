%% Fixture for the cold-handle leak bound (dreamvm-test).
%%
%% `run/1` spawns N processes that each allocate an `atomics` array and a
%% `counters` array, use them, and exit normally. It returns once every process
%% is down, so the caller can check that no array outlives its last holder.
-module(cold_handle_churn).
-export([run/1]).

run(N) ->
    Refs = [element(2, spawn_monitor(fun work/0)) || _ <- lists:seq(1, N)],
    [receive {'DOWN', Ref, process, _, normal} -> ok end || Ref <- Refs],
    ok.

work() ->
    Atomics = atomics:new(4, []),
    Counters = counters:new(2, []),
    ok = atomics:put(Atomics, 1, 7),
    ok = counters:add(Counters, 1, 1),
    7 = atomics:get(Atomics, 1),
    1 = counters:get(Counters, 1),
    ok.
