%% Real-bytecode oracle for selected direct-port term-build settlement.
%%
%% The receive boundary lets the Rust harness install a one-shot observation
%% immediately before ports/0 builds its result. A live RAM-file port supplied
%% by the harness makes the successful list nonempty. The caught system_limit
%% arm observes the scheduler's defined transaction-failure terminal after a
%% test-only continuation-arm refusal, without using an unrelated host-open
%% error path.
-module(selected_port_build_retirement).
-export([probe/0, probe_data/0, probe_return/0]).

probe() ->
    receive
        continue -> ok
    end,
    try observed_ports() of
        {ports, Ports = [_ | _]} ->
            case all_ports(Ports) of
                true -> port_success;
                false -> non_port_member
            end;
        {ports, []} -> no_ports
    catch
        error:system_limit -> caught_system_limit
    end.

observed_ports() ->
    {ports, erlang:ports()}.

all_ports([]) ->
    true;
all_ports([Port | Ports]) when is_port(Port) ->
    all_ports(Ports);
all_ports(_) ->
    false.

%% The harness supplies a live RAM-file port. A runtime update retains a nested
%% resident map and a live ETS reference through opaque port data publication.
probe_data() ->
    receive
        {continue, Port} ->
            Tid = ets:new(port_payload, [set]),
            Base = #{1 => v, 2 => v, 3 => v, 4 => v, 5 => v, 6 => v,
                     7 => v, 8 => v, 9 => v, 10 => v, 11 => v, 12 => v,
                     13 => v, 14 => v, 15 => v, 16 => v, 17 => v, 18 => v,
                     19 => v, 20 => v, 21 => v, 22 => v, 23 => v, 24 => v,
                     25 => v, 26 => v, 27 => v, 28 => v, 29 => v, 30 => v,
                     31 => v, 32 => v, nested => undefined},
            Value = Base#{nested := #{tid => Tid, value => {deep, [1, 2]}}},
            true = erlang:port_set_data(Port, Value),
            Recovered = erlang:port_get_data(Port),
            Nested = maps:get(nested, Recovered),
            {deep, [1, 2]} = maps:get(value, Nested),
            RecoveredTid = maps:get(tid, Nested),
            true = ets:insert(RecoveredTid, {key, retained}),
            [{key, retained}] = ets:lookup(Tid, key),
            true = erlang:exit(Port, Value),
            ets:delete(Tid),
            port_data_success
    end.

%% Retain an unnamed table's payload reference inside the completed result.
%% The table's lifetime ends with this process; its reference remains an opaque
%% value in the immutable result and must preserve its original payload owner.
probe_return() ->
    Tid = ets:new(return_payload, [set]),
    Base = #{1 => v, 2 => v, 3 => v, 4 => v, 5 => v, 6 => v,
             7 => v, 8 => v, 9 => v, 10 => v, 11 => v, 12 => v,
             13 => v, 14 => v, 15 => v, 16 => v, 17 => v, 18 => v,
             19 => v, 20 => v, 21 => v, 22 => v, 23 => v, 24 => v,
             25 => v, 26 => v, 27 => v, 28 => v, 29 => v, 30 => v,
             31 => v, 32 => v, nested => undefined},
    Base#{nested := #{tid => Tid, value => {deep, [1, 2]}}}.
