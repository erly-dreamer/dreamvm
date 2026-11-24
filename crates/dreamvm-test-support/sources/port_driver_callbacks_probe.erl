-module(port_driver_callbacks_probe).
-export([main/1]).

main(_) ->
    P = open_port({spawn_executable, "/bin/cat"}, [binary, use_stdio]),
    true = register(callback_probe, P),
    Results = [capture(fun() -> erlang:port_control(P, 0, []) end),
               capture(fun() -> erts_internal:port_control(P, 0, []) end),
               capture(fun() -> erlang:port_call(callback_probe, 0, probe) end),
               capture(fun() -> erts_internal:port_call(callback_probe, 0, probe) end)],
    TracePort = (dbg:trace_port(ip, 0))(),
    TraceControls = [control_shape(fun() -> erlang:port_control(TracePort, $p, []) end),
                     control_shape(fun() -> erts_internal:port_control(TracePort, $p, []) end)],
    TraceState = [erlang:port_info(TracePort, name),
                  erlang:port_info(TracePort, connected) =:= {connected, self()},
                  lists:member(TracePort, erlang:ports())],
    io:format("callbacks=~p trace=~p state=~p~n", [Results, TraceControls, TraceState]),
    Closed = open_port({spawn_executable, "/bin/cat"}, [binary, use_stdio]),
    true = port_close(Closed),
    true = register(callback_process_probe, self()),
    Invalid = [
        {integer_target, 42, $p, []},
        {pid_target, self(), $p, []},
        {tuple_target, {not_a_port}, $p, []},
        {missing_name, missing_callback_probe, $p, []},
        {process_name, callback_process_probe, $p, []},
        {closed_target, Closed, $p, []},
        {atom_operation, TracePort, invalid_operation, []},
        {float_operation, TracePort, 112.0, []},
        {negative_operation, TracePort, -1, []},
        {above_u32_operation, TracePort, (1 bsl 32) + $p, []},
        {big_operation, TracePort, 1 bsl 70, []},
        {negative_big_operation, TracePort, -(1 bsl 70), []},
        {u32_max_unsupported, P, (1 bsl 32) - 1, []},
        {integer_data, TracePort, $p, 42},
        {partial_bitstring, TracePort, $p, <<1:1>>},
        {invalid_byte, TracePort, $p, [256]},
        {improper_data, TracePort, $p, [1 | invalid_tail]},
        {mixed_target_operation, {not_a_port}, invalid_operation, 42},
        {mixed_name_operation, missing_callback_probe, invalid_operation, 42},
        {mixed_operation_data, TracePort, invalid_operation, 42}
    ],
    Identities = [{P, os_port, <<"#Port<os_port>">>},
                  {TracePort, trace_port, <<"#Port<trace_port>">>},
                  {Closed, closed_port, <<"#Port<closed_port>">>},
                  {self(), caller, <<"<caller>">>}],
    Validation = [validate(Case, Identities) || Case <- Invalid],
    io:format("validation=~p~n", [Validation]),
    true = unregister(callback_process_probe),
    true = port_close(P),
    true = port_close(TracePort),
    false = lists:member(TracePort, erlang:ports()),
    halt(0).

control_shape(Fun) ->
    case capture(Fun) of
        {returned, <<0, Port:16>>} when Port > 0 -> listen_port;
        Other -> Other
    end.

capture(Fun) ->
    try Fun() of Value -> {returned, Value}
    catch error:Reason -> {error, Reason}
    end.

validate({Label, Target, Operation, Data}, Identities) ->
    Public = control_failure(fun() -> erlang:port_control(Target, Operation, Data) end,
                             Identities),
    Private = control_failure(fun() -> erts_internal:port_control(Target, Operation, Data) end,
                              Identities),
    {Label, Public, Private}.

control_failure(Fun, Identities) ->
    try Fun() of Value -> {returned, Value}
    catch Class:Reason:Stack ->
        [Frame | _] = Stack,
        %% Preserve the actual BIF frame and its formatter metadata. Only
        %% opaque identities from these exact live/closed Port controls vary.
        Text = unicode:characters_to_binary(erl_error:format_exception(Class, Reason, [Frame])),
        {Class, Reason, frame_shape(Frame, Identities), normalize_text(Text, Identities)}
    end.

frame_shape({Module, Function, Arguments, Info}, Identities) when is_list(Arguments) ->
    {Module, Function, [identity_shape(Arg, Identities) || Arg <- Arguments], Info};
frame_shape(Frame, _Identities) -> Frame.

identity_shape(Value, Identities) when is_port(Value); is_pid(Value) ->
    case lists:keyfind(Value, 1, Identities) of
        {Value, Role, _} -> Role;
        false -> error({unknown_identity, Value})
    end;
identity_shape(Value, _Identities) -> Value.

normalize_text(Text, Identities) ->
    lists:foldl(fun({Identity, _Role, Replacement}, Acc) ->
        Needle = case Identity of
            Port when is_port(Port) -> port_to_list(Port);
            Pid when is_pid(Pid) -> pid_to_list(Pid)
        end,
        binary:replace(Acc, list_to_binary(Needle), Replacement, [global])
    end, Text, Identities).
