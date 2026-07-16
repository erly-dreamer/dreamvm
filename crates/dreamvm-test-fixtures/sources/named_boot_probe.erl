-module(named_boot_probe).
-behaviour(application).

-export([alias_roundtrip/0, connected_nodes/0, identity/0, net_ticktime/0,
         put_state/1, start/2, state/0, stop/1]).

alias_roundtrip() ->
    Plain = erlang:alias(),
    Plain ! plain_alias,
    PlainDelivery = receive
        plain_alias -> delivered
    after 0 ->
        missing
    end,
    PlainNode = node(Plain),
    PlainUnalias = erlang:unalias(Plain),

    Monitor = erlang:monitor(process, self(), [{alias, explicit_unalias}]),
    Monitor ! monitor_alias,
    MonitorDelivery = receive
        monitor_alias -> delivered
    after 0 ->
        missing
    end,
    MonitorNode = node(Monitor),
    MonitorDemonitor = erlang:demonitor(Monitor, [flush]),

    {PlainNode, PlainDelivery, PlainUnalias,
     MonitorNode, MonitorDelivery, MonitorDemonitor}.

connected_nodes() ->
    nodes().

identity() ->
    {node(), is_alive(), erlang:get_cookie(), erlang:system_info(creation),
     is_pid(whereis(net_kernel))}.

net_ticktime() ->
    net_kernel:get_net_ticktime().

put_state(Value) ->
    persistent_term:put({?MODULE, state}, Value).

state() ->
    persistent_term:get({?MODULE, state}).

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
