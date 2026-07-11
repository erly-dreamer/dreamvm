%% Local function-call floor: one BEAM local call + add + compare per iteration.
%% Two-point over N isolates the per-local-call cost -- the BEAM analogue of the
%% Rust fn-call floor. This is the "local function call" end of the
%% process-fabric OOM reference (gen_server:call hop / local-call).
-module(callfloor).
-export([run/1]).
run(N) -> loop(N, 0).
loop(0, A) -> A;
loop(N, A) when N > 0 -> loop(N - 1, A + 1).
