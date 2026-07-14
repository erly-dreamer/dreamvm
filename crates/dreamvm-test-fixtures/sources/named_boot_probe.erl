-module(named_boot_probe).
-behaviour(application).

-export([identity/0, start/2, stop/1]).

identity() ->
    {node(), is_alive(), erlang:get_cookie(), erlang:system_info(creation),
     is_pid(whereis(net_kernel))}.

start(_Type, _Args) ->
    case {node(), is_alive(), whereis(net_kernel)} of
        {'app_boot@127.0.0.1', true, NetKernel} when is_pid(NetKernel) ->
            {ok, spawn(fun loop/0)};
        Observed ->
            {error, {wrong_boot_identity, Observed}}
    end.

stop(Worker) ->
    Worker ! stop,
    ok.

loop() ->
    receive
        stop -> ok
    end.
