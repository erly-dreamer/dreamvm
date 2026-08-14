%% Pinned admission-home placement fixture.
%%
%% A BEAM-initiated `spawn/1,3` child stays on the spawning scheduler. When that
%% physical admission home differs from the base pid-id resolver, the scheduler
%% publishes a static routing override so sibling delivery still reaches the
%% exact resident owner.
%%
%% `run/1` spawns K children all from one parent process (so all are created on
%% the parent's scheduler), each running `child/0`, a tight CPU-bound spin that
%% stays runnable across slots. The pinned-residency oracle
%% (`dreamvm-sched/tests/pinned_spawn_placement.rs`) asserts that every child
%% remains on the parent's scheduler, physical residency and routing agree, and
%% only non-base homes receive static override entries.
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
