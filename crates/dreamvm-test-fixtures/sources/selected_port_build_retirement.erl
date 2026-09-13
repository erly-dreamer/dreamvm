%% Real-bytecode oracle for selected direct-port term-build settlement.
%%
%% The receive boundary lets the Rust harness install a one-shot observation
%% immediately before ports/0 builds its result. A live RAM-file port supplied
%% by the harness makes the successful list nonempty. The caught system_limit
%% arm observes the scheduler's defined transaction-failure terminal after a
%% test-only continuation-arm refusal, without using an unrelated host-open
%% error path.
-module(selected_port_build_retirement).
-export([probe/0]).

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
