%% Public distribution parity for self-directed work.
%%
%% OTP treats the live node's own name as the local distribution entry. An
%% explicit connect therefore succeeds without a peer, while an external pid
%% with that node name and a different creation resolves immediately as noproc.
-module(self_node_routing).
-export([connect_case/0, monitor_case/0]).

connect_case() ->
    ConnectedBefore = nodes(connected),
    Result = net_kernel:connect_node(node()),
    ConnectedAfter = nodes(connected),
    [{connect_self, Result},
     {connected_set_unchanged, ConnectedAfter =:= ConnectedBefore},
     {self_absent_from_peers, not lists:member(node(), ConnectedAfter)}
     | liveness_report()].

monitor_case() ->
    ConnectedBefore = nodes(connected),
    StalePid = other_creation_pid(self()),
    Ref = erlang:monitor(process, StalePid),
    MonitorResult =
        receive
            {'DOWN', Ref, process, StalePid, noproc} -> true
        after 1000 ->
            false
        end,
    TaggedRef = erlang:monitor(process, StalePid, [{tag, stale_down}]),
    TaggedResult =
        receive
            {stale_down, TaggedRef, process, StalePid, noproc} -> true
        after 1000 ->
            false
        end,
    timer:sleep(100),
    ConnectedAfter = nodes(connected),
    {monitors, Monitors} = process_info(self(), monitors),
    [{monitor_noproc, MonitorResult},
     {monitor_tag_noproc, TaggedResult},
     {monitor_state_empty, Monitors =:= []},
     {connected_set_unchanged, ConnectedAfter =:= ConnectedBefore},
     {self_absent_from_peers, not lists:member(node(), ConnectedAfter)}
     | liveness_report()].

other_creation_pid(Pid) ->
    [CreationEnd | Rest] = lists:reverse(binary_to_list(term_to_binary(Pid))),
    OtherCreationEnd =
        case CreationEnd of
            0 -> 1;
            1 -> 2;
            _ -> CreationEnd - 1
        end,
    binary_to_term(list_to_binary(lists:reverse([OtherCreationEnd | Rest]))).

liveness_report() ->
    timer:sleep(100),
    [{node_alive, erlang:is_alive()},
     {net_kernel_alive, registered_alive(net_kernel)},
     {file_server_alive, registered_alive(file_server_2)},
     {file_server_roundtrip, bounded_file_probe()},
     {kernel_sup_alive, registered_alive(kernel_sup)},
     {application_controller_alive, registered_alive(application_controller)}].

registered_alive(Name) ->
    case whereis(Name) of
        Pid when is_pid(Pid) -> erlang:is_process_alive(Pid);
        _ -> false
    end.

bounded_file_probe() ->
    Parent = self(),
    Ref = make_ref(),
    spawn(fun() -> Parent ! {Ref, file:get_cwd()} end),
    receive
        {Ref, {ok, _}} -> true;
        {Ref, _} -> false
    after 1000 ->
        false
    end.
