-module(selected_custom_tracer).
-export([run/0, meta_target/1]).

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
    ok = meta_callbacks(),
    custom_tracer_ok.

%% Generic callbacks are deliberate: no optional call callback ABI is assumed.
meta_callbacks() ->
    MFA = {?MODULE, meta_target, 1},
    State = {self(), {meta_emit, make_ref(), [7, 8]}},
    1 = erlang:trace_pattern(MFA, true,
                            [{meta, 'Elixir.PortedNif.Native', State}]),
    {meta, {'Elixir.PortedNif.Native', State}} = erlang:trace_info(MFA, meta),
    Payload = {meta_payload, make_ref(), <<4, 5>>},
    Payload = meta_target(Payload),
    receive
        {custom_meta, call, State, Tracee, {?MODULE, meta_target, [Payload]},
         #{timestamp := timestamp} = Options}
          when Tracee =:= self(), map_size(Options) =:= 1 -> ok
    after 1000 -> error(meta_callback_timeout)
    end,
    1 = erlang:trace_pattern(MFA, false, [meta]),
    RemoveState = {self(), {meta_remove, make_ref(), [7, 8]}},
    1 = erlang:trace_pattern(MFA, true,
                            [{meta, 'Elixir.PortedNif.Native', RemoveState}]),
    Payload = meta_target(Payload),
    {meta, []} = erlang:trace_info(MFA, meta),
    receive {custom_meta, _, _, _, _, _} -> error(unexpected_meta_callback)
    after 0 -> ok
    end.

meta_target(Value) -> Value.
