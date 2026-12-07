%% Spawn replies, sequential tracing, monitor and spawn options, and node monitor
%% options. spawn_options_otp29.rs runs each scenario on DREAM and on the pinned OTP and
%% compares the terms they return, in which pids and references have names.
-module(spawn_options_probe).
-export([run/1, replies/0, seq_spawns/0, seq_requests/0, seq_order/0, seq_refusal/0,
         seq_child_order/0, bad_options/0, spawn_monitors/0, named_port_monitors/0,
         process_settings/0, system_max_heap/0, node_monitors/0, live_port_monitor/1,
         live_port_alias/2, child/1, idle/0, report/1]).

%% Each scenario has a process and a group leader of its own.
run(Scenario) ->
    Leader = spawn(fun() -> receive stop -> ok end end),
    {Pid, Monitor} = spawn_monitor(fun() ->
                                           group_leader(Leader, self()),
                                           exit({returned, ?MODULE:Scenario()})
                                   end),
    receive {'DOWN', Monitor, process, Pid, {returned, Result}} -> Leader ! stop, Result end.

%% The reply to a request comes before every signal of its child, even one that fails
%% to start.
replies() ->
    process_flag(trap_exit, true),
    [begin
         Ref = spawn_request(no_such_module, f, [], [{reply, Reply}, {reply_tag, {tag, Reply}},
                                                     link, monitor]),
         Queued = case process_info(self(), message_queue_len) of
                      {message_queue_len, N} -> N > 0
                  end,
         Expected = case Reply of yes -> 3; success_only -> 3; _ -> 2 end,
         {Reply, Queued, [reply_shape(M, Ref) || M <- collect(Expected)]}
     end || Reply <- [yes, no, error_only, success_only]].

reply_shape({Tag, Ref, ok, Pid}, Ref) when is_pid(Pid) -> {Tag, ok};
reply_shape({'DOWN', Ref, process, _, {Reason, _}}, Ref) -> {down, Reason};
reply_shape({'EXIT', _, {Reason, _}}, _) -> {exit, Reason}.

seq_spawns() ->
    Long = [x || _ <- count(300)],
    with_tracer(fun(Tracer) ->
        [traced(Tracer, fun() -> Spawn() end)
         || Spawn <- [fun() -> spawn(?MODULE, child, [self()]) end,
                      fun() -> spawn_link(?MODULE, child, [self()]) end,
                      fun() -> spawn_monitor(?MODULE, child, [self()]) end,
                      fun() ->
                              spawn_opt(?MODULE, child, [self()],
                                        [{monitor, [{tag, {my, tag}}]}, {priority, high}])
                      end,
                      fun() -> Self = self(), spawn(fun() -> child(Self) end) end]]
            ++ [seq_arity(Tracer, Long)]
    end).

%% A request with more arguments than any function takes.
seq_arity(Tracer, Args) ->
    start_token(),
    _ = spawn(?MODULE, child, Args),
    stop_token(),
    [element(3, element(5, Msg)) || {send, _, _, _, Msg} <- events(Tracer),
                                    element(1, Msg) =:= spawn_request].

seq_requests() ->
    with_tracer(fun(Tracer) ->
        [traced(Tracer, fun() ->
             Ref = spawn_request(?MODULE, child, [self()],
                                 [{reply, Reply}, {reply_tag, {tag, Reply}}, monitor]),
             Before = seq_trace_info(),
             case lists_member(Reply, [yes, success_only]) of
                 true -> receive {{tag, Reply}, Ref, ok, Pid} -> {Pid, Ref, Before} end;
                 false -> {none, Ref, Before}
             end
         end) || Reply <- [yes, no, error_only, success_only]]
    end).

%% Process and sequential trace events of one spawn, to one tracer.
seq_order() ->
    with_tracer(fun(Tracer) ->
        [begin
             1 = erlang:trace(self(), true, [procs, {tracer, Tracer}]),
             start_token(),
             Spawn(),
             stop_token(),
             1 = erlang:trace(self(), false, [procs]),
             [case Event of
                  {Kind, _, _, _, Msg} -> {Kind, element(1, Msg)};
                  {trace, spawn, {M, F, Args}} -> {trace, spawn, M, F, length(Args)};
                  Other -> Other
              end || Event <- events(Tracer)]
         end || Spawn <- [fun() -> spawn_link(?MODULE, idle, []) end,
                          fun() ->
                                  Ref = spawn_request(?MODULE, idle, [], [link]),
                                  receive {spawn_reply, Ref, ok, _} -> ok end
                          end]]
    end).

%% The trace of a spawn comes before everything its child does on another scheduler.
seq_child_order() ->
    with_tracer(fun(Tracer) ->
        [begin
             start_token(),
             _ = spawn_opt(?MODULE, child, [self()], [{scheduler, N rem 2 + 1}]),
             stop_token(),
             receive {child, _, _} -> ok end,
             case events(Tracer, 0) of
                 [{send, _, _, _, Msg} | _] -> element(1, Msg);
                 Events -> Events
             end
         end || N <- count(100)]
    end).

%% A refused request neither advances the token nor clears it.
seq_refusal() ->
    start_token(),
    _ = seq_trace_info(),
    Ref = spawn_request(?MODULE, idle, [], [bogus]),
    Sent = seq_trace_info(),
    receive {spawn_reply, Ref, error, Reason} -> ok end,
    Received = seq_trace_info(),
    stop_token(),
    {Reason, Sent, Received}.

%% Runs Spawn with a token and reports its events, the parent's token afterwards and the
%% token its child started with.
traced(Tracer, Spawn) ->
    start_token(),
    Spawned = Spawn(),
    After = seq_trace_info(),
    stop_token(),
    {Pid, Ref, Before} = case Spawned of
                             {P, R, B} -> {P, R, B};
                             {P, R} -> {P, R, none};
                             P -> {P, no_ref, none}
                         end,
    receive {child, Child, Started} -> ok end,
    Pid =:= none orelse (Pid = Child),
    {group_leader, Leader} = process_info(self(), group_leader),
    Events = events(Tracer),
    Request = [element(2, M) || {_, _, _, _, M} <- Events, element(1, M) =:= spawn_request],
    Names = [{self(), parent}, {Child, child}, {Leader, leader}, {Ref, ref}]
        ++ [{R1, request_ref} || R1 <- Request],
    name({Before, After, Started, Events}, Names).

child(Parent) ->
    Info = seq_trace_info(),
    erlang:seq_trace(sequential_trace_token, []),
    Parent ! {child, self(), Info}.

idle() -> receive after 50 -> ok end.

with_tracer(Run) ->
    {Tracer, Monitor} = spawn_monitor(fun() -> tracer([]) end),
    _ = erlang:system_flag(sequential_tracer, Tracer),
    Result = Run(Tracer),
    _ = erlang:system_flag(sequential_tracer, false),
    Tracer ! stop,
    receive {'DOWN', Monitor, process, Tracer, normal} -> Result end.

tracer(Events) ->
    receive
        {events, From} ->
            %% The events of a sender that already waits here are in the queue.
            From ! {events, lists_reverse(Events)},
            tracer([]);
        stop -> ok;
        {seq_trace, _, {'receive', Serial, From, To, Msg}} ->
            tracer([{received, Serial, From, To, Msg} | Events]);
        {seq_trace, _, {Kind, Serial, From, To, Msg}} ->
            tracer([{Kind, Serial, From, To, Msg} | Events]);
        {trace, _, spawn, _, Mfa} -> tracer([{trace, spawn, Mfa} | Events]);
        {trace, _, Event, _} -> tracer([{trace, Event} | Events]);
        _ -> tracer(Events)
    end.

events(Tracer) -> events(Tracer, 20).

events(Tracer, Ms) ->
    receive after Ms -> ok end,
    Tracer ! {events, self()},
    receive {events, Events} -> Events end.

start_token() ->
    erlang:seq_trace(label, 17),
    erlang:seq_trace(send, true),
    erlang:seq_trace('receive', true),
    erlang:seq_trace(serial, {0, 5}).

stop_token() -> erlang:seq_trace(sequential_trace_token, []).

seq_trace_info() ->
    case erlang:seq_trace_info(serial) of
        {serial, Serial} -> Serial;
        Other -> Other
    end.

bad_options() ->
    Monitor = [[], [priority], [{tag, t}], [{alias, demonitor}], [{alias, bogus}], [alias],
               [bogus], [{tag, a, b}], [{bogus, 1}], [priority | tail], bogus],
    Spawn = [[{link, []}], [{link, [priority]}], [{link, [bogus]}], [{link, priority}],
             [{async_dist, true}], [{async_dist, bogus}], [{tag, t}], [bogus], [{priority, bogus}],
             [{min_heap_size, -1}], [{max_heap_size, 100}, {min_heap_size, 1000}],
             [link | tail], bogus, [{bogus, 1, 2}], [{message_queue_data, bogus}], [{1, 2}]]
        ++ [[{monitor, M}] || M <- Monitor],
    process_flag(trap_exit, true),
    {[attempt(fun() -> monitor(process, self(), M) end) || M <- Monitor],
     [attempt(fun() -> spawn_opt(?MODULE, idle, [], O) end) || O <- Spawn],
     [attempt(fun() -> spawn_opt(fun ?MODULE:idle/0, O) end) || O <- Spawn],
     [attempt(fun() -> request(O) end)
      || O <- Spawn ++ [[{reply, bogus}], [{reply, no}, bogus], [{reply, success_only}, bogus],
                        [bogus, {reply_tag, mine}, {reply, error_only}]]]}.

request(Options) ->
    Ref = spawn_request(?MODULE, idle, [], Options),
    receive
        {Tag, Ref, error, Reason} -> {Tag, Reason};
        {spawn_reply, Ref, ok, _} -> ok
    after 0 -> silent
    end.

attempt(Fun) ->
    try Fun() of
        {Pid, Ref} when is_pid(Pid), is_reference(Ref) -> ok;
        Ok when is_pid(Ok); is_reference(Ok) -> ok;
        Other -> Other
    catch
        error:Reason:Stack -> {Reason, cause(Stack)}
    end.

cause([{_, _, _, Info} | _]) ->
    case [I || {error_info, I} <- Info] of
        [#{cause := Cause}] -> Cause;
        _ -> none
    end.

%% The monitor a spawn makes takes the options of monitor/3.
spawn_monitors() ->
    Spawns = [fun(M) -> spawn_opt(?MODULE, report, [self()], [{monitor, M}]) end,
              fun(M) -> Self = self(), spawn_opt(fun() -> report(Self) end, [{monitor, M}]) end,
              fun(M) ->
                      Ref = spawn_request(?MODULE, report, [self()], [{monitor, M}]),
                      receive {spawn_reply, Ref, ok, Pid} -> {Pid, Ref} end
              end],
    [[spawn_monitor_with(Spawn, M) || M <- [[{tag, {my, tag}}],
                                            [{alias, explicit_unalias}],
                                            [{alias, demonitor}, {tag, down}],
                                            [{alias, reply_demonitor}]]]
     ++ [priority_down(Spawn)] || Spawn <- Spawns].

spawn_monitor_with(Spawn, Options) ->
    {Pid, Ref} = Spawn(Options),
    Pid ! {go, Ref},
    Got = [case M of
               {via_alias, N} -> {via_alias, N};
               {Tag, Ref, process, Pid, Reason} -> {Tag, Reason}
           end || M <- collect_for(100)],
    Ref ! late,
    Late = receive late -> true after 20 -> false end,
    {Options, Got, Late, erlang:unalias(Ref)}.

%% A priority 'DOWN' overtakes the messages already waiting.
priority_down(Spawn) ->
    {Pid, Ref} = Spawn([priority]),
    self() ! waiting,
    Pid ! {go, self()},
    receive after 50 -> ok end,
    [case M of
         {'DOWN', Ref, process, Pid, Reason} -> Reason;
         Other -> Other
     end || M <- collect_for(20)].

report(_) ->
    receive {go, To} -> To ! {via_alias, 1}, To ! {via_alias, 2}, ok end.

named_port_monitors() ->
    [begin
         Ref = monitor(port, Target, Options),
         receive {Tag, Ref, port, Object, Reason} -> {Tag, Object =:= {no_such_port, node()}, Reason}
         after 1000 -> none end
     end || Target <- [no_such_port, {no_such_port, node()}],
            Options <- [[], [{tag, {my, tag}}], [priority, {tag, other}]]]
        ++ [begin
                Ref = monitor(port, no_such_port, [{alias, Alias}]),
                receive {'DOWN', Ref, port, _, noproc} -> ok end,
                {Alias, alias_works(Ref), erlang:unalias(Ref)}
            end || Alias <- [explicit_unalias, demonitor, reply_demonitor]].

alias_works(Ref) ->
    Ref ! {alias, Ref},
    receive {alias, Ref} -> true after 20 -> false end.

%% DREAM only: whether the alias of a live port's monitor works, first while the port is
%% open and then again, and whether demonitor(Ref, [info]) and unalias(Ref) found it.
live_port_alias(Port, Alias) ->
    Ref = monitor(port, Port, [{alias, Alias}]),
    Works = [alias_works(Ref), alias_works(Ref)],
    {Works, demonitor(Ref, [info]), alias_works(Ref), erlang:unalias(Ref)}.

%% DREAM only: the messages of a process that monitors a live port which then closes.
live_port_monitor(Port) ->
    self() ! waiting,
    Ref = monitor(port, Port, [{tag, {my, tag}}, priority]),
    receive after 20 -> ok end,
    [case M of
         {Tag, Ref, port, Port, Reason} -> {Tag, Reason};
         Other -> Other
     end || M <- collect_for(20)].

process_settings() ->
    Options = [{min_heap_size, 1000}, {max_heap_size, #{size => 5000, kill => false}},
               {async_dist, true}, {fullsweep_after, 7}, {message_queue_data, off_heap}],
    Items = [async_dist, message_queue_data],
    Read = fun(Pid) ->
                   {garbage_collection, Gc} = process_info(Pid, garbage_collection),
                   [#{size := Size, kill := Kill}] = [M || {max_heap_size, M} <- Gc],
                   {process_info(Pid, Items), Size, Kill,
                    [T || {K, _} = T <- Gc, K =:= min_heap_size orelse K =:= fullsweep_after]}
           end,
    Opt = spawn_opt(?MODULE, idle, [], Options),
    Ref = spawn_request(?MODULE, idle, [], Options),
    receive {spawn_reply, Ref, ok, Requested} -> ok end,
    Flags = [process_flag(async_dist, V) || V <- [true, true, false, false]],
    {Read(Opt), Read(Requested), Flags, process_info(self(), async_dist)}.

%% A spawn without a max_heap_size of its own is held to the system's.
system_max_heap() ->
    Old = erlang:system_flag(max_heap_size, 5000),
    Result = [{attempt(fun() -> spawn_opt(?MODULE, idle, [], O) end),
               attempt(fun() -> request(O) end)}
              || O <- [[], [{min_heap_size, 10000}], [{min_heap_size, 1000}],
                       [{min_heap_size, 10000}, {max_heap_size, 0}],
                       [{max_heap_size, 20000}, {min_heap_size, 10000}]]],
    _ = erlang:system_flag(max_heap_size, Old),
    Result.

node_monitors() ->
    Good = [[], [nodedown_reason, connection_id, {node_type, all}],
            [{node_type, visible}, {node_type, visible}],
            #{}, #{connection_id => true, node_type => hidden, nodedown_reason => false}],
    Bad = [bogus, {node_type, all}, [bogus], [connection_id, bogus, nodedown_reason, {a, b}],
           [bogus, {node_type, all}, {x, y}], [{node_type, bogus}],
           [{node_type, visible}, bogus, {node_type, hidden}],
           [{node_type, visible}, {node_type, 1}], [{connection_id, false}], [1, 2.0, "s"],
           #{bogus => 1, node_type => all}, #{list => true}, #{node_type => 1, bogus => 2},
           #{connection_id => 1, nodedown_reason => 2}, #{nodedown_reason => maybe_so},
           #{1 => 2, {a} => [b], connection_id => false}],
    %% Only the frames of net_kernel's own option check; its callers are not DREAM's.
    Improper = [begin
                    {error, {internal_error, {'EXIT', {function_clause, Stack}}}} =
                        net_kernel:monitor_nodes(true, O),
                    [{net_kernel, check_opt, [_, _, _, _], _} = Check | _] = Stack,
                    Check
                end || O <- [[bogus | tail], [{node_type, all}, bogus | tail]]],
    {Improper,
     [net_kernel:monitor_nodes(Flag, O) || O <- Good, Flag <- [true, false]],
     [net_kernel:monitor_nodes(true, O) || O <- Bad],
     [net_kernel:monitor_nodes(bogus, O) || O <- [[], [bogus], #{}, bogus]],
     [net_kernel:monitor_nodes(Flag) || Flag <- [true, false, bogus]]}.

collect(0) -> [];
collect(N) -> receive M -> [M | collect(N - 1)] after 1000 -> [timeout] end.

collect_for(Ms) -> receive M -> [M | collect_for(Ms)] after Ms -> [] end.

count(0) -> [];
count(N) -> [N | count(N - 1)].

lists_member(X, L) -> [] =/= [Y || Y <- L, Y =:= X].

lists_reverse(L) -> lists_reverse(L, []).
lists_reverse([], Acc) -> Acc;
lists_reverse([H | T], Acc) -> lists_reverse(T, [H | Acc]).

name(Term, Names) ->
    case [N || {T, N} <- Names, T =:= Term] of
        [Name | _] -> Name;
        [] when is_tuple(Term) -> list_to_tuple(name(tuple_to_list(Term), Names));
        [] when is_list(Term), Term =/= [] -> [name(hd(Term), Names) | name(tl(Term), Names)];
        [] when is_function(Term) -> a_fun;
        [] -> Term
    end.
