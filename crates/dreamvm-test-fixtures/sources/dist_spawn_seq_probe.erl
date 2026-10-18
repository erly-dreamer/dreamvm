%% Distributed spawn sequence tracing uses two sender events and a synthetic
%% receiver-side reply before argument reception. Keep the complete event list.
-module(dist_spawn_seq_probe).
-export([main/1, run/3, child/1, tracer/1]).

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
        LocalTracer ! {dump, Parent},
        Local = receive {events, LocalEvents} -> LocalEvents
                after 5000 -> error(local_trace_timeout) end,
        RemoteTracer ! {dump, Parent},
        Remote = receive {events, RemoteEvents} -> RemoteEvents
                 after 5000 -> error(remote_trace_timeout) end,
        Roles = [{Parent, parent}, {Child, child}, {Leader, group_leader},
                 {Ref, request_ref}, {node(), requester_node}, {Peer, target_node}],
        Result = normalize({Outcome, Local, Remote}, Roles),
        Expected = expected(Opts, Previous, Serial),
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

tracer(Events) ->
    receive
        {seq_trace, Label, Event} -> tracer([{Label, Event} | Events]);
        {dump, From} -> From ! {events, lists:reverse(Events)}, tracer([])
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
