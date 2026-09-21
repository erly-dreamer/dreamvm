-module(named_boot_probe).
-behaviour(application).

-export([alias_roundtrip/0, connected_nodes/0, identity/0, net_ticktime/0,
         node_one_guard/2, node_one_result/1, put_state/1, start/2, state/0,
         stop/1]).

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

%% Keep node/1's selected identity projection observable through real
%% bytecode. The exceptional path retains the exact public BIF frame and its
%% original identity-shaped or invalid argument.
node_one_result(Value) ->
    try erlang:node(Value) of
        Node -> {ok, Node}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [Argument], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        Argument,
                        erl_erts_errors
                    }}
            end
    end.

%% Guard success returns the exact node atom. Invalid values follow the guard
%% fail label without materializing the expression form's badarg terminal.
node_one_guard(Value, Expected) when node(Value) =:= Expected -> Expected;
node_one_guard(_, _) -> invalid.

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
