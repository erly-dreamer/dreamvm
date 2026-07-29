#!/usr/bin/env escript
%%! -noshell

%% OTP 29.0.1 sources exercised here:
%% - lib/stdlib/src/gen.erl:239-276, 317-319, 549-554
%% - lib/stdlib/src/gen_server.erl:2007-2073
%% - lib/kernel/src/pg.erl:272-352, 639-645
%% - lib/kernel/src/net_kernel.erl:468-676
%% - erts/emulator/beam/erl_proc_sig_queue.c:4910-5036

main(["--verify", Existing]) ->
    {ok, Bytes} = file:read_file(Existing),
    Committed = binary_to_term(Bytes),
    Live = capture_transcript(),
    Projection = project(Committed),
    Projection = project(Live),
    ok;
main([Output]) ->
    Transcript = capture_transcript(),
    ok = file:write_file(Output, term_to_binary(Transcript, [{minor_version, 2}])).

capture_transcript() ->
    Parent = self(),
    Plain = capture_call(
        plain,
        Parent,
        fun(Server) -> gen:call(Server, '$gen_call', messaging_oracle_request, infinity) end
    ),
    Alias = capture_call(
        alias,
        Parent,
        fun(Server) ->
            RequestId = gen:send_request(Server, '$gen_call', messaging_oracle_request),
            gen:receive_response(RequestId, 5000)
        end
    ),
    MultiCall = capture_multi_call(Parent),
    NamedDown = capture_named_down(),
    {PgJoin, PgLeave} = capture_pg_deltas(),
    {NodeUp, NodeDown} = capture_node_events(),
    Undef = capture_undef(),
    [
        {plain_gen_call, Plain},
        {alias_gen_call, Alias},
        {multi_call_gen_call, MultiCall},
        {named_down, NamedDown},
        {pg_join, PgJoin},
        {pg_leave, PgLeave},
        {nodeup, NodeUp},
        {nodedown, NodeDown},
        {undef, Undef}
    ].

capture_call(Kind, Parent, CallerFun) ->
    Server = spawn(fun() ->
        receive
            Message = {'$gen_call', From, messaging_oracle_request} ->
                Parent ! {captured, Kind, Message},
                gen:reply(From, ok)
        end
    end),
    _Caller = spawn(fun() ->
        Result = run_safely(fun() -> CallerFun(Server) end),
        Parent ! {caller_result, Kind, Result}
    end),
    Message = receive
        {captured, Kind, Captured} -> Captured
    after 5000 ->
        error({capture_timeout, Kind})
    end,
    receive
        {caller_result, Kind, _Result} -> Message
    after 5000 ->
        error({caller_timeout, Kind})
    end.

capture_multi_call(Parent) ->
    Name = dreamvm_messaging_oracle_server,
    Server = spawn(fun() ->
        receive
            Message = {'$gen_call', From, messaging_oracle_request} ->
                Parent ! {captured, multi_call, Message},
                gen:reply(From, ok)
        end
    end),
    true = register(Name, Server),
    _Caller = spawn(fun() ->
        Result = run_safely(fun() ->
            gen_server:multi_call([node()], Name, messaging_oracle_request, 5000)
        end),
        Parent ! {caller_result, multi_call, Result}
    end),
    Message = receive
        {captured, multi_call, Captured} -> Captured
    after 5000 ->
        error(multi_call_capture_timeout)
    end,
    receive
        {caller_result, multi_call, _Result} -> Message
    after 5000 ->
        error(multi_call_caller_timeout)
    end.

capture_named_down() ->
    Name = dreamvm_messaging_oracle_missing,
    Node = node(),
    Ref = erlang:monitor(process, {Name, Node}),
    receive
        Down = {'DOWN', Ref, process, {Name, Node}, noproc} -> Down
    after 5000 ->
        error(named_down_timeout)
    end.

capture_pg_deltas() ->
    Group = dreamvm_messaging_oracle_group,
    {ok, Pg} = pg:start_link(),
    Member = spawn(fun() -> receive stop -> ok end end),
    {Subscription, _Members} = pg:monitor(Group),
    ok = pg:join(Group, Member),
    Join = receive
        JoinMessage = {Subscription, join, Group, _} -> JoinMessage
    after 5000 ->
        error(pg_join_timeout)
    end,
    ok = pg:leave(Group, Member),
    Leave = receive
        LeaveMessage = {Subscription, leave, Group, _} -> LeaveMessage
    after 5000 ->
        error(pg_leave_timeout)
    end,
    ok = pg:demonitor(Subscription),
    Member ! stop,
    unlink(Pg),
    exit(Pg, shutdown),
    {Join, Leave}.

capture_node_events() ->
    Name = list_to_atom("dreamvm_messaging_oracle_" ++ os:getpid()),
    {ok, NetKernel} = net_kernel:start([Name, shortnames]),
    Options = #{connection_id => true, node_type => all, nodedown_reason => true},
    ok = net_kernel:monitor_nodes(true, Options),
    {ok, Peer, PeerNode} = peer:start_link(#{
        name => peer:random_name(dreamvm_messaging_oracle_peer),
        connection => standard_io,
        wait_boot => 30000
    }),
    pong = net_adm:ping(PeerNode),
    NodeUp = receive
        Up = {nodeup, PeerNode, _UpInfo} -> Up
    after 30000 ->
        error(nodeup_timeout)
    end,
    ok = peer:stop(Peer),
    NodeDown = receive
        Down = {nodedown, PeerNode, _DownInfo} -> Down
    after 30000 ->
        error(nodedown_timeout)
    end,
    ok = net_kernel:monitor_nodes(false, Options),
    unlink(NetKernel),
    {NodeUp, NodeDown}.

capture_undef() ->
    try apply('Elixir.Tokenboard.Rules', weight, [token])
    catch
        Class:Reason:Stacktrace -> {Class, Reason, Stacktrace}
    end.

run_safely(Fun) ->
    try Fun()
    catch
        Class:Reason:Stacktrace -> {Class, Reason, Stacktrace}
    end.

project(Transcript) ->
    {plain_gen_call, Plain} = lists:keyfind(plain_gen_call, 1, Transcript),
    {alias_gen_call, Alias} = lists:keyfind(alias_gen_call, 1, Transcript),
    {multi_call_gen_call, MultiCall} = lists:keyfind(multi_call_gen_call, 1, Transcript),
    {named_down, NamedDown} = lists:keyfind(named_down, 1, Transcript),
    {pg_join, PgJoin} = lists:keyfind(pg_join, 1, Transcript),
    {pg_leave, PgLeave} = lists:keyfind(pg_leave, 1, Transcript),
    {nodeup, NodeUp} = lists:keyfind(nodeup, 1, Transcript),
    {nodedown, NodeDown} = lists:keyfind(nodedown, 1, Transcript),
    {undef, Undef} = lists:keyfind(undef, 1, Transcript),
    {
        project_gen_call(Plain),
        project_gen_call(Alias),
        project_gen_call(MultiCall),
        project_named_down(NamedDown),
        project_pg(PgJoin, PgLeave),
        project_nodes(NodeUp, NodeDown),
        project_undef(Undef)
    }.

project_gen_call({'$gen_call', {From, Tag}, Payload}) ->
    {gen_call, is_pid(From), project_reply_tag(Tag), Payload}.

project_reply_tag(Tag) when is_reference(Tag) ->
    plain_ref;
project_reply_tag([alias | Ref]) when is_reference(Ref) ->
    alias_ref;
project_reply_tag([[alias | Alias] | Monitor])
        when is_reference(Alias), is_reference(Monitor) ->
    multi_call_alias_ref.

project_named_down({'DOWN', Ref, process, {Name, Node}, Reason}) ->
    {named_down, is_reference(Ref), Name, is_atom(Node), Reason}.

project_pg(
    {JoinRef, join, Group, JoinPids},
    {LeaveRef, leave, Group, LeavePids}
) ->
    {
        pg,
        is_reference(JoinRef),
        JoinRef =:= LeaveRef,
        Group,
        all_pids(JoinPids),
        JoinPids =:= LeavePids
    }.

all_pids(Pids) when is_list(Pids) ->
    Pids =/= [] andalso lists:all(fun is_pid/1, Pids).

project_nodes(
    {nodeup, Node, UpInfo},
    {nodedown, Node, DownInfo}
) ->
    {
        nodes,
        is_atom(Node),
        maps:is_key(connection_id, UpInfo),
        maps:get(node_type, UpInfo),
        maps:get(connection_id, UpInfo) =:= maps:get(connection_id, DownInfo),
        maps:get(node_type, DownInfo),
        maps:get(nodedown_reason, DownInfo)
    }.

project_undef({Class, Reason, [{Module, Function, Args, _Location} | _]}) ->
    {undef, Class, Reason, Module, Function, length(Args)}.
