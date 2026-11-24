-module(ring).
-export([run/2, loop/1]).

%% Spawn N processes in a ring; pass a token K hops; return the hop count
%% recorded by the process that receives the final token.
%% N >= 1, K >= 0.
run(N, K) when N >= 1, K >= 0 ->
    Caller = self(),
    First = spawn(ring, loop, [Caller]),
    Last = build_chain(N - 1, Caller, First),
    Last ! {next, First},
    case K of
        0 -> 0;
        _ ->
            First ! {token, K},
            receive
                {done, Count} -> Count
            end
    end.

build_chain(0, _Caller, Last) -> Last;
build_chain(N, Caller, Prev) when N > 0 ->
    New = spawn(ring, loop, [Caller]),
    Prev ! {next, New},
    build_chain(N - 1, Caller, New).

%% Worker: wait for the Next neighbour, then enter the token loop.
loop(Caller) ->
    receive
        {next, Next} -> loop(Next, Caller, 0)
    end.

loop(Next, Caller, Count) ->
    receive
        {token, 0} ->
            Caller ! {done, Count};
        {token, K} ->
            Next ! {token, K - 1},
            loop(Next, Caller, Count + 1)
    end.
