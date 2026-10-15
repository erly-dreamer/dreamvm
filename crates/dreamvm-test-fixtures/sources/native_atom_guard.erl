%% Exact atom assertion through an ordinary external return.
%% The loop keeps an arbitrary original value across the external call.
-module(native_atom_guard).
-export([checked/2, loop/2]).

checked(N, Value) ->
    try loop(N, Value) of
        Result -> {ok, Result}
    catch
        Class:Reason:Stack ->
            [{?MODULE, loop, 2, _} | _] = Stack,
            {Class, Reason, ?MODULE, loop, 2}
    end.

loop(0, Value) -> Value;
loop(N, Value) when N > 0 ->
    ok = nif_resource_fixture:echo(Value),
    loop(N - 1, Value).
