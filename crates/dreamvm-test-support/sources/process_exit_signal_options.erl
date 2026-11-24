%% OTP 28/29 exit-signal and link options: `exit_signal/2,3`, `exit/3`,
%% `link/2`, priority aliases, and priority links.
%%
%% OTP's authority is `send_exit_signal_bif`, `link_opt`, and `erts_link_opts`
%% in erts/emulator/beam/bif.c, plus `handle_exit_signal` in
%% erts/emulator/beam/erl_proc_sig_queue.c. `exit_signal/2` has no
%% self-suicide quirk: a self-sent signal is handled at the next signal
%% handling point (a receive), and `normal` is ignored unless trapping.
%% Output is pid-free and printed by the program itself, so the two engines
%% compare byte for byte. Map iteration order is unspecified, so error_info
%% maps are printed as sorted key lists.
-module(process_exit_signal_options).
-export([run/0]).

run() ->
    io:format("~0p~n", [[{self_signals, self_signals()},
                          {alias_signals, alias_signals()},
                          {priority_links, priority_links()},
                          {link_traces, link_traces()},
                          {errors, errors()}]]).

%% Runs F in a monitored child and returns {ExitReason, MessagesChildSent}.
child(F) ->
    Parent = self(),
    {Pid, Mon} = spawn_monitor(fun() -> F(Parent) end),
    Reason = receive {'DOWN', Mon, process, Pid, R} -> R after 2000 -> timeout end,
    {Reason, drain()}.

drain() ->
    receive {probe, M} -> [M | drain()] after 50 -> [] end.

tell(Parent, M) -> Parent ! {probe, M}.

%% Receives every queued message without blocking, in queue order.
queued() ->
    receive M -> [shape(M) | queued()] after 0 -> [] end.

shape({'EXIT', From, R}) when From =:= self() -> {'EXIT', self, R};
shape({'EXIT', From, R}) when is_pid(From) -> {'EXIT', pid, R};
shape(M) -> M.

self_signals() ->
    [child(fun(P) ->
               true = erlang:exit_signal(self(), normal),
               tell(P, ran),
               receive nope -> ok after 0 -> ok end,
               tell(P, survived)
           end),
     child(fun(P) ->
               erlang:exit_signal(self(), normal),
               process_flag(trap_exit, true),
               receive nope -> ok after 0 -> ok end,
               tell(P, queued())
           end),
     child(fun(P) ->
               erlang:exit_signal(self(), boom),
               tell(P, ran),
               receive nope -> ok after 0 -> ok end,
               tell(P, after_receive)
           end),
     child(fun(P) ->
               process_flag(trap_exit, true),
               erlang:exit_signal(self(), kill),
               tell(P, ran),
               receive nope -> ok after 0 -> ok end,
               tell(P, after_receive)
           end),
     child(fun(P) ->
               process_flag(trap_exit, true),
               erlang:exit_signal(self(), boom),
               self() ! m,
               receive nope -> ok after 0 -> ok end,
               tell(P, queued())
           end),
     child(fun(P) ->
               process_flag(trap_exit, true),
               self() ! a,
               erlang:exit(self(), normal),
               self() ! b,
               receive nope -> ok after 0 -> ok end,
               tell(P, queued())
           end),
     child(fun(P) ->
               process_flag(trap_exit, true),
               erlang:exit(self(), boom, [priority]),
               self() ! m,
               receive nope -> ok after 0 -> ok end,
               tell(P, queued())
           end),
     child(fun(P) ->
               true = erlang:exit(self(), normal, []),
               tell(P, ran)
           end),
     %% exit/2's quirk: normal to itself terminates a non-trapping caller
     %% before the call returns (`exit2_suicide`), and is a message when trapping.
     child(fun(P) ->
               erlang:exit(self(), normal),
               tell(P, ran)
           end),
     child(fun(P) ->
               process_flag(trap_exit, true),
               erlang:exit(self(), normal),
               self() ! m,
               receive nope -> ok after 0 -> ok end,
               tell(P, queued())
           end),
     child(fun(P) ->
               process_flag(trap_exit, true),
               true = erlang:exit_signal(self(), normal),
               self() ! m,
               receive nope -> ok after 0 -> ok end,
               tell(P, queued())
           end),
     %% A linked process exiting normal: ignored unless trapping.
     child(fun(P) ->
               Peer = spawn_link(fun() -> receive go -> ok end end),
               Peer ! go,
               receive after 50 -> ok end,
               tell(P, survived_linked_normal)
           end),
     child(fun(P) ->
               process_flag(trap_exit, true),
               Peer = spawn_link(fun() -> receive go -> ok end end),
               Peer ! go,
               receive {'EXIT', Peer, Why} -> tell(P, {trapped_linked, Why})
               after 1000 -> tell(P, no_exit_message) end
           end)].

alias_signals() ->
    [child(fun(P) ->
               process_flag(trap_exit, true),
               A = alias([priority]),
               self() ! m1,
               true = erlang:exit_signal(A, boom, [priority]),
               self() ! m2,
               receive nope -> ok after 0 -> ok end,
               tell(P, queued())
           end),
     child(fun(P) ->
               process_flag(trap_exit, true),
               A = alias([priority]),
               self() ! m1,
               erlang:exit_signal(A, boom),
               receive nope -> ok after 0 -> ok end,
               tell(P, queued())
           end),
     child(fun(P) ->
               process_flag(trap_exit, true),
               A = alias(),
               self() ! m1,
               erlang:exit_signal(A, boom, [priority]),
               receive nope -> ok after 0 -> ok end,
               tell(P, queued())
           end),
     child(fun(P) ->
               A = alias(),
               true = unalias(A),
               erlang:exit_signal(A, boom),
               receive nope -> ok after 0 -> ok end,
               tell(P, inactive_alias_ignored)
           end),
     child(fun(P) ->
               A = alias(),
               erlang:exit_signal(A, normal),
               receive nope -> ok after 0 -> ok end,
               tell(P, normal_ignored),
               process_flag(trap_exit, true),
               erlang:exit_signal(A, kill),
               receive nope -> ok after 0 -> ok end,
               tell(P, after_kill)
           end),
     remote_priority_alias(),
     child(fun(P) ->
               tell(P, erlang:exit_signal(make_ref(), boom)),
               tell(P, erlang:exit_signal(make_ref(), boom, [priority]))
           end)].

%% A priority exit from another process overtakes messages already queued.
remote_priority_alias() ->
    Parent = self(),
    Child = spawn(fun() ->
                      process_flag(trap_exit, true),
                      A = alias([priority]),
                      Parent ! {alias, self(), A},
                      receive go -> ok end,
                      Parent ! {remote, queued()}
                  end),
    A = receive {alias, Child, Al} -> Al end,
    Child ! m1,
    Child ! m2,
    erlang:exit_signal(A, boom, [priority]),
    Child ! go,
    receive {remote, Q} -> Q after 2000 -> timeout end.

priority_links() ->
    Linked = fun(Opts, Relink) ->
                 child(fun(P) ->
                           process_flag(trap_exit, true),
                           Self = self(),
                           Peer = spawn(fun() -> receive die -> exit(peer_died) end end),
                           true = link(Peer, Opts),
                           Relink(Peer),
                           Self ! m1,
                           Peer ! die,
                           timer:sleep(50),
                           Self ! m2,
                           tell(P, queued())
                       end)
             end,
    [Linked([priority], fun(_) -> ok end),
     Linked([], fun(_) -> ok end),
     Linked([priority], fun(Peer) -> link(Peer) end),
     Linked([], fun(Peer) -> link(Peer, [priority]) end),
     Linked([priority], fun(Peer) -> unlink(Peer), link(Peer) end),
     child(fun(P) ->
               process_flag(trap_exit, true),
               Dead = spawn(fun() -> ok end),
               timer:sleep(20),
               self() ! m1,
               tell(P, link(Dead, [priority])),
               timer:sleep(20),
               tell(P, queued())
           end),
     child(fun(P) ->
               Dead = spawn(fun() -> ok end),
               timer:sleep(20),
               tell(P, try link(Dead, [priority]) catch error:R -> {error, R} end)
           end)].

link_traces() ->
    Parent = self(),
    Tracer = spawn(fun() -> collect(Parent, []) end),
    Peer = spawn(fun() -> receive stop -> ok end end),
    {Traced, Mon} =
        spawn_monitor(fun() ->
                          receive go -> ok end,
                          true = link(self()),
                          _ = try link(foo, [priority]) catch error:_ -> badarg end,
                          _ = try link(Peer, [bogus]) catch error:_ -> badopt end,
                          true = link(Peer, [priority]),
                          true = link(Peer),
                          true = unlink(Peer),
                          Tracer ! done
                      end),
    1 = erlang:trace(Traced, true, [procs, {tracer, Tracer}]),
    Traced ! go,
    receive {'DOWN', Mon, process, Traced, _} -> ok end,
    Peer ! stop,
    receive {events, Events} -> [trace_shape(E, Traced, Peer) || E <- Events]
    after 2000 -> timeout
    end.

collect(Parent, Acc) ->
    receive
        done -> Parent ! {events, lists:reverse(Acc)};
        {trace, _, Tag, _} = E when Tag =:= link; Tag =:= unlink -> collect(Parent, [E | Acc]);
        _ -> collect(Parent, Acc)
    end.

trace_shape({trace, T, Tag, Data}, T, Peer) ->
    {Tag, if Data =:= T -> self; Data =:= Peer -> peer; true -> Data end}.

errors() ->
    E = fun(F) ->
            try F() of
                V -> {ok, V}
            catch
                C:R:St ->
                    [{erlang, Fn, Args, [{error_info, Info}]} | _] = St,
                    {C, R, Fn, Args, lists:sort(maps:to_list(Info))}
            end
        end,
    [E(fun() -> erlang:exit_signal(foo, r) end),
     E(fun() -> erlang:exit_signal(foo, r, []) end),
     E(fun() -> erlang:exit_signal(foo, r, [bogus]) end),
     E(fun() -> erlang:exit_signal(foo, r, bogus) end),
     E(fun() -> erlang:exit_signal(foo, r, [priority | tail]) end),
     E(fun() -> erlang:exit(foo, r, []) end),
     E(fun() -> erlang:exit(foo, r, [priority, bogus]) end),
     E(fun() -> erlang:exit(foo, r) end),
     E(fun() -> erlang:link(foo, []) end),
     E(fun() -> erlang:link(foo, [bogus]) end),
     E(fun() -> erlang:link(foo, priority) end),
     E(fun() -> erlang:link(foo) end),
     E(fun() -> erlang:link(self(), [priority]) end),
     E(fun() -> erlang:exit_signal(self(), normal, [priority]) end)].
