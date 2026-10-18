%% slot_route_lookups.erl -- a process that gives up its slot on every
%% iteration, so a test can count what one slot round trip costs the PID
%% directory. `yield_loop(N)` runs N `erlang:yield/0` round trips.
-module(slot_route_lookups).
-export([yield_loop/1]).

yield_loop(0) -> ok;
yield_loop(N) ->
    erlang:yield(),
    yield_loop(N - 1).
