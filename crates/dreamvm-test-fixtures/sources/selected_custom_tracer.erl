-module(selected_custom_tracer).
-export([run/0]).

run() ->
    Parent = self(),
    State = {Parent, {retained, make_ref(), [7, 8]}},
    Worker = spawn(fun() ->
        receive {send, Destination, Message} -> Destination ! Message end,
        receive stop -> ok end
    end),
    1 = erlang:trace(Worker, true,
                     [send, {tracer, 'Elixir.PortedNif.Native', State}]),
    {tracer, {'Elixir.PortedNif.Native', State}} = erlang:trace_info(Worker, tracer),
    Payload = {payload, make_ref(), <<1, 2, 3>>},
    Worker ! {send, Parent, Payload},
    receive Payload -> ok after 1000 -> error(payload_timeout) end,
    receive
        {custom_trace, send, State, Worker, Payload, #{extra := Parent} = Options}
          when map_size(Options) =:= 1 -> ok
    after 1000 -> error(callback_timeout)
    end,
    badarg = try erlang:trace(Worker, true, [send, {tracer, Parent}]) of
        Unexpected -> {unexpected_replacement, Unexpected}
    catch error:Reason -> Reason
    end,
    {tracer, {'Elixir.PortedNif.Native', State}} = erlang:trace_info(Worker, tracer),
    1 = erlang:trace(Worker, false, [send]),
    1 = erlang:trace(Worker, true, [send, {tracer, Parent}]),
    {tracer, Parent} = erlang:trace_info(Worker, tracer),
    1 = erlang:trace(Worker, false, [send]),
    Worker ! stop,
    receive {custom_trace, _, _, _, _, _} -> error(duplicate_callback)
    after 0 -> ok
    end,
    custom_tracer_ok.
