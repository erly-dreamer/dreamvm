%% Permanent admission-home placement fixture.
%%
%% Ordinary BEAM births spread across online scheduler homes. Each child stays
%% on its exact admission home. When that home differs from the base pid-id
%% resolver, the scheduler publishes a static routing override so sibling
%% delivery still reaches the exact resident owner.
%%
%% `run/1` spawns K children from one parent, each running `child/0`, a tight
%% CPU-bound spin that stays runnable across slots. The admission-home oracle
%% (`dreamvm-sched/tests/pinned_spawn_placement.rs`) drives all workers and
%% checks online-home spreading, permanent physical residency, sibling routing,
%% and removal of the original static override after the child departs.
%% The fixture's executable behavior remains an ordinary BEAM spawn burst.
-module(fairness_spawn_burst).
-export([run/1, child/0]).

%% Spawn K CPU-bound children from this one parent process, then keep the parent
%% busy so the scheduler keeps cycling (the oracle drives a bounded slot budget).
run(0) ->
    spin(1000000);
run(K) when is_integer(K), K > 0 ->
    spawn(fairness_spawn_burst, child, []),
    run(K - 1).

%% A child: tight CPU-bound spin so it stays runnable across many slots and its
%% reductions advance every slot it runs.
child() ->
    spin(50000000).

spin(0) -> done;
spin(N) when is_integer(N), N > 0 -> spin(N - 1).
