%% slot_route_lookups.erl -- a process that gives up its slot on every
%% iteration, so a test can count what one slot round trip costs the PID
%% directory. `yield_loop(N)` runs N `erlang:yield/0` round trips.
%% `from_list_400/0` is a yielding BIF call cheap enough to finish in one slot.
-module(slot_route_lookups).
-export([yield_loop/1, from_list_400/0]).

yield_loop(0) -> ok;
yield_loop(N) ->
    erlang:yield(),
    yield_loop(N - 1).

%% A map construction that takes several yielding slices but far fewer than a
%% slot's reductions.
from_list_400() ->
    maps:from_list([{I, I} || I <- lists:seq(1, 400)]).
