%% Distributed spawn sequence tracing uses two sender events and a synthetic
%% receiver-side reply before argument reception. Keep the complete event list.
-module(dist_spawn_seq_probe).
-export([main/1, run/3, run_graph/1, child/1, child_graph/1, tracer/1]).

main([Peer, Direction]) ->
    pong = net_adm:ping(Peer),
    [begin
         Result = try
             case Direction of
                 outgoing -> run(Peer, Opts, Seed);
                 incoming -> erpc:call(Peer, ?MODULE, run, [node(), Opts, Seed])
             end
         catch Class:Reason:Stack -> {caught, Class, Reason, Stack}
         end,
         io:format("SPAWN_SEQ=~0p~n", [{Direction, Seed, Opts, Result}])
     end || Seed <- [{0, 0}, {7, 41}], Opts <- [[], [unknown]]],
    Graph = try
        case Direction of
            outgoing -> run_graph(Peer);
            incoming -> erpc:call(Peer, ?MODULE, run_graph, [node()])
        end
    catch GraphClass:GraphReason:GraphStack ->
        {caught, GraphClass, GraphReason, GraphStack}
    end,
    io:format("SPAWN_SEQ=~0p~n", [{Direction, graph_delayed, Graph}]),
    halt(0).

run(Peer, Opts, {Previous, Serial}) ->
    Parent = self(),
    Leader = group_leader(),
    LocalTracer = spawn(?MODULE, tracer, [[]]),
    RemoteTracer = spawn(Peer, ?MODULE, tracer, [[]]),
    seq_trace:set_system_tracer(LocalTracer),
    erpc:call(Peer, seq_trace, set_system_tracer, [RemoteTracer]),
    try
        seq_trace:set_token(label, 37),
        seq_trace:set_token(send, true),
        seq_trace:set_token('receive', true),
        seq_trace:set_token(serial, {Previous, Serial}),
        Ref = spawn_request(Peer, ?MODULE, child, [Parent], Opts),
        {Child, Outcome} = receive
            {spawn_reply, Ref, ok, Pid} ->
                receive {child_token, Pid, Token} -> {Pid, {child_token, Token}}
                after 5000 -> error(child_report_timeout) end;
            {spawn_reply, Ref, error, Reason} -> {none, {refused, Reason}}
        after 5000 -> error(spawn_reply_timeout) end,
        seq_trace:set_token([]),
        Expected = expected(Opts, Previous, Serial),
        {_, ExpectedLocal, ExpectedRemote} = Expected,
        Local = dump(LocalTracer, Parent, length(ExpectedLocal), local_trace_timeout),
        Remote = dump(RemoteTracer, Parent, length(ExpectedRemote), remote_trace_timeout),
        Roles = [{Parent, parent}, {Child, child}, {Leader, group_leader},
                 {Ref, request_ref}, {node(), requester_node}, {Peer, target_node}],
        Result = normalize({Outcome, Local, Remote}, Roles),
        case Result of
            Expected -> Result;
            _ -> error({spawn_seq_mismatch, Expected, Result})
        end
    after
        seq_trace:set_token([]),
        seq_trace:set_system_tracer(false),
        erpc:call(Peer, seq_trace, set_system_tracer, [false]),
        exit(LocalTracer, kill),
        exit(RemoteTracer, kill)
    end.

child(Parent) ->
    Token = seq_trace:get_token(),
    Parent ! {child_token, self(), Token}.

%% A traced process's `seq_trace` event and a later request from another
%% process reach the tracer as signals from different senders, which OTP orders
%% only per sender. So a dump names how many events the expected stream holds:
%% the tracer answers once it has them, with anything else already queued, or
%% after a bound, so a missing or extra event still shows as a mismatch.
tracer(Events) ->
    receive
        {seq_trace, Label, Event} -> tracer([{Label, Event} | Events]);
        {dump, From, Count} -> await_events(Count, Events, From)
    end.

await_events(Count, Events, From) when length(Events) >= Count ->
    reply_events(drain(Events), From);
await_events(Count, Events, From) ->
    receive
        {seq_trace, Label, Event} -> await_events(Count, [{Label, Event} | Events], From)
    after 5000 -> reply_events(Events, From)
    end.

drain(Events) ->
    receive {seq_trace, Label, Event} -> drain([{Label, Event} | Events])
    after 0 -> Events
    end.

reply_events(Events, From) ->
    From ! {events, lists:reverse(Events)},
    tracer([]).

dump(Tracer, From, Count, Timeout) ->
    Tracer ! {dump, From, Count},
    receive {events, Events} -> Events
    after 10000 -> error(Timeout)
    end.

normalize(Term, Roles) ->
    case lists:keyfind(Term, 1, Roles) of
        {Term, Role} -> Role;
        false when is_pid(Term); is_reference(Term) ->
            error({unknown_trace_identity, Term});
        false when is_tuple(Term) ->
            list_to_tuple([normalize(Value, Roles) || Value <- tuple_to_list(Term)]);
        false when is_list(Term) -> [normalize(Value, Roles) || Value <- Term];
        false -> Term
    end.

expected(Opts, Previous, Serial) ->
    Request = {spawn_request, request_ref, parent, group_leader,
               {?MODULE, child, 1}, Opts},
    RequestSend = {37, {send, {Previous, Serial + 1}, parent, target_node, Request}},
    ArgumentsSend = {37, {send, {Previous, Serial + 2}, parent, target_node, [parent]}},
    case Opts of
        [] ->
            Token = {3, 37, Serial + 2, parent, Previous},
            Reply = {spawn_reply, request_ref, ok, child},
            Report = {child_token, child, Token},
            {{child_token, Token},
             [RequestSend, ArgumentsSend,
              {37, {'receive', {Serial + 1, Serial + 2}, child, parent, Reply}},
              {37, {'receive', {Serial + 2, Serial + 3}, child, parent, Report}}],
             [{37, {'receive', {Previous, Serial + 1}, parent, child, Request}},
              {37, {send, {Serial + 1, Serial + 2}, child, parent, Reply}},
              {37, {'receive', {Previous, Serial + 2}, parent, child, [parent]}},
              {37, {send, {Serial + 2, Serial + 3}, child, parent, Report}}]};
        [unknown] ->
            Reply = {spawn_reply, request_ref, error, badopt},
            {{refused, badopt},
             [RequestSend, ArgumentsSend,
              {37, {'receive', {Serial + 1, Serial + 2}, target_node, parent, Reply}}],
             [{37, {'receive', {Previous, Serial + 1}, parent, target_node, Request}},
              {37, {send, {Serial + 1, Serial + 2}, target_node, parent, Reply}}]}
    end.

%% Selectively receive local sends before the older distributed reply. The
%% arriving reply must not move the parent's already-advanced clock backward.
run_graph(Peer) ->
    Parent = self(),
    Leader = group_leader(),
    Label = binary_to_term(term_to_binary({trace_label, [1, 2], <<"owned graph">>})),
    LocalTracer = spawn(?MODULE, tracer, [[]]),
    RemoteTracer = spawn(Peer, ?MODULE, tracer, [[]]),
    seq_trace:set_system_tracer(LocalTracer),
    erpc:call(Peer, seq_trace, set_system_tracer, [RemoteTracer]),
    try
        seq_trace:set_token(label, Label),
        seq_trace:set_token(send, true),
        seq_trace:set_token('receive', true),
        seq_trace:set_token(serial, {7, 41}),
        Ref = spawn_request(Peer, ?MODULE, child_graph, [Parent], []),
        [Parent ! {advance, I} || I <- [1, 2, 3]],
        true = erlang:garbage_collect(),
        [receive {advance, I} -> ok
         after 5000 -> error(advance_receive_timeout) end || I <- [1, 2, 3]],
        {Child, Token} = receive
            {spawn_reply, Ref, ok, Pid} ->
                receive {child_token, Pid, Value} -> {Pid, Value}
                after 5000 -> error(graph_child_report_timeout) end
        after 5000 -> error(graph_spawn_reply_timeout) end,
        Parent ! {after_reply, Parent},
        receive {after_reply, Parent} -> ok
        after 5000 -> error(after_reply_timeout) end,
        seq_trace:set_token([]),
        Expected = expected_graph(Label),
        {_, ExpectedLocal, ExpectedRemote} = Expected,
        Local = dump(LocalTracer, Parent, length(ExpectedLocal), graph_local_trace_timeout),
        Remote = dump(RemoteTracer, Parent, length(ExpectedRemote),
                      graph_remote_trace_timeout),
        Roles = [{Parent, parent}, {Child, child}, {Leader, group_leader},
                 {Ref, request_ref}, {node(), requester_node}, {Peer, target_node}],
        Result = normalize({{child_token, Token}, Local, Remote}, Roles),
        case Result of
            Expected -> Result;
            _ -> error({spawn_graph_seq_mismatch, Expected, Result})
        end
    after
        seq_trace:set_token([]),
        seq_trace:set_system_tracer(false),
        erpc:call(Peer, seq_trace, set_system_tracer, [false]),
        exit(LocalTracer, kill),
        exit(RemoteTracer, kill)
    end.

child_graph(Parent) ->
    true = erlang:garbage_collect(),
    Token = seq_trace:get_token(),
    Parent ! {child_token, self(), Token}.

expected_graph(Label) ->
    Request = {spawn_request, request_ref, parent, group_leader,
               {?MODULE, child_graph, 1}, []},
    Token = {3, Label, 43, parent, 7},
    Reply = {spawn_reply, request_ref, ok, child},
    Report = {child_token, child, Token},
    Advances = [{Label, {send, {7, 43 + I}, parent, parent, {advance, I}}}
                || I <- [1, 2, 3]],
    Receives = [{Label, {'receive', {7, 43 + I}, parent, parent, {advance, I}}}
                || I <- [1, 2, 3]],
    {{child_token, Token},
     [{Label, {send, {7, 42}, parent, target_node, Request}},
      {Label, {send, {7, 43}, parent, target_node, [parent]}}]
     ++ Advances ++ Receives ++
     [{Label, {'receive', {42, 43}, child, parent, Reply}},
      {Label, {'receive', {43, 44}, child, parent, Report}},
      {Label, {send, {44, 47}, parent, parent, {after_reply, parent}}},
      {Label, {'receive', {44, 47}, parent, parent, {after_reply, parent}}}],
     [{Label, {'receive', {7, 42}, parent, child, Request}},
      {Label, {send, {42, 43}, child, parent, Reply}},
      {Label, {'receive', {7, 43}, parent, child, [parent]}},
      {Label, {send, {43, 44}, child, parent, Report}}]}.
