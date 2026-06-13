%% Spawn-placement re-homing fixture (multi-scheduler M3).
%%
%% WHY THIS EXISTS: R6 placed a BEAM-initiated `spawn/1,3` child on the
%% *spawning* scheduler; M3 re-homes a freshly-spawned child to its
%% pid-id home (`child.id() % N`) immediately after it is created, while it
%% carries no accumulated execution state (the cheapest empty-state migration).
%% This restores home-by-pid-id placement coherence for spawn BURSTS proactively,
%% complementing M2's reactive steal-on-idle.
%%
%% `run/1` spawns K children all from one parent process (so all are created on
%% the parent's scheduler), each running `child/0` -- a tight CPU-bound spin that
%% stays runnable across slots. The M3 oracle
%% (`dreamvm-sched/tests/spawn_placement_rehoming.rs`) then asserts that the
%% children landed on their `child.id() % N` home (not all on the parent's
%% scheduler), that `home_is_local` agrees with where each child actually lives,
%% and that the migration override directory stays EMPTY (M3 re-homes to the pure
%% resolver home, so no override entry is needed -- the pure `pid.id() % N` already
%% routes correctly).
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
