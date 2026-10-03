%% Passive socket setup and calls used by the selected scheduler trap tests.
-module(async_bif_trap).
-export([listener/2, receive_one/2, accept_one/1, recv/2, send/2, connect/3,
         worker/0, process_info_tail/1, process_info_helper/1, process_info_probe/2]).

listener(Parent, Mode) ->
    {ok, Listener} = gen_tcp:listen(0, [Mode, {active, false}]),
    {ok, Port} = inet:port(Listener),
    Parent ! {listener, Port, Listener},
    receive stop -> gen_tcp:close(Listener) end.

receive_one(Parent, Mode) ->
    {ok, Listener} = gen_tcp:listen(0, [Mode, {active, false}]),
    {ok, Port} = inet:port(Listener),
    Parent ! {listening, Port},
    {ok, Socket} = gen_tcp:accept(Listener),
    ok = gen_tcp:close(Listener),
    Parent ! {accepted, Socket},
    Result = gen_tcp:recv(Socket, 0),
    ok = gen_tcp:close(Socket),
    Result.

accept_one(Listener) -> gen_tcp:accept(Listener).
recv(Socket, Length) -> gen_tcp:recv(Socket, Length).
send(Socket, Data) -> gen_tcp:send(Socket, Data).
connect(Address, Port, Options) -> gen_tcp:connect(Address, Port, Options).
worker() -> 99.
process_info_tail(Target) ->
    Result = process_info_helper(Target),
    {resumed, Result}.
process_info_helper(Target) -> erlang:process_info(Target, dictionary).

process_info_probe(Target, Key) -> erlang:process_info(Target, Key).
