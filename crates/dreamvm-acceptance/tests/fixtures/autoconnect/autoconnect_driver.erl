%% Driver for the send / remote-spawn auto-connect differential.
%%
%% Every function runs on whichever node the harness `rpc`s it to, so one
%% source answers the question on a DREAM daemon and on a real C BEAM node,
%% and the two answers are directly comparable.
%%
%% Each probe answers with a single distinctive ATOM rather than a structured
%% term: the harness compares printed output, and a flat atom survives that
%% round trip legibly. Every probe requires the caller to be UNCONNECTED from
%% the peer and says so explicitly (`*_precondition_lost`) rather than quietly
%% passing, because bringing the link up is the behaviour under test and a
%% probe on an already-meshed pair proves nothing.
-module(autoconnect_driver).

-export([arm/0, collect/0, peers/0, send_probe/1, noconnect_probe/1,
         spawn_request_probe/1, ghost_probe/0]).

-define(TARGET, autoconnect_target).
-define(GHOST, 'autoconnect_ghost@127.0.0.1').

%% Bounded so a node that never connects still REPORTS a negative answer inside
%% the harness's rpc budget. A probe that blocked for a generous timeout would
%% surface as "rpc round-trip timed out", which says nothing about which probe
%% failed or how.
-define(CONNECT_WAIT_MS, 5000).
-define(SPAWN_REPLY_WAIT_MS, 10000).

%% A registered mailbox the cross-node probes address by name. Idempotent, so a
%% retry does not fail on the existing registration.
arm() ->
    case whereis(?TARGET) of
        undefined ->
            Pid = spawn(fun() -> loop([]) end),
            true = register(?TARGET, Pid),
            armed;
        _Pid ->
            armed
    end.

loop(Seen) ->
    receive
        {collect, From, Ref} ->
            From ! {Ref, lists:reverse(Seen)},
            loop([]);
        Msg ->
            loop([Msg | Seen])
    end.

%% Drain what this node's registered mailbox has received since the last call.
collect() ->
    case whereis(?TARGET) of
        undefined ->
            not_armed;
        Pid ->
            Ref = make_ref(),
            Pid ! {collect, self(), Ref},
            receive
                {Ref, Seen} -> Seen
            after 5000 -> collect_timeout
            end
    end.

peers() -> nodes().

await(_Pred, 0) -> timeout;
await(Pred, N) ->
    case Pred() of
        true -> ok;
        false -> timer:sleep(100), await(Pred, N - 1)
    end.

connected(Node) ->
    await(fun() -> lists:member(Node, nodes()) end, ?CONNECT_WAIT_MS div 100).

%% ---------------------------------------------------------------------------
%% Probes
%% ---------------------------------------------------------------------------

%% `erlang:send/3` with `[noconnect]` must answer the atom `noconnect` and must
%% NOT bring the connection up. Run this BEFORE `send_probe/1` on the same
%% pair: refusing to connect is exactly what leaves the pair still virgin for
%% the probe that follows.
noconnect_probe(Node) ->
    case lists:member(Node, nodes()) of
        true ->
            noconnect_precondition_lost;
        false ->
            Ret = erlang:send({?TARGET, Node}, hello_noconnect, [noconnect]),
            timer:sleep(1000),
            case {Ret, lists:member(Node, nodes())} of
                {noconnect, false} -> noconnect_refused;
                {noconnect, true} -> noconnect_connected_anyway;
                {Other, _} -> {noconnect_unexpected_return, Other}
            end
    end.

%% A send to `{RegName, Node}` on a node this one is not connected to must
%% bring the connection up. Delivery is checked separately, by `collect/0` on
%% the peer: connecting without delivering would be its own bug.
send_probe(Node) ->
    case lists:member(Node, nodes()) of
        true ->
            send_precondition_lost;
        false ->
            _ = ({?TARGET, Node} ! hello_autoconnect),
            case connected(Node) of
                ok -> send_connected;
                timeout -> send_never_connected
            end
    end.

%% `spawn_request/4` on an unconnected but REACHABLE node must bring the
%% connection up and answer `{spawn_reply, Ref, ok, Pid}` with a pid on the
%% peer. `spawn/4` reaches the same machinery -- `erlang:spawn/4` on a remote
%% node calls `erlang:spawn_opt/5`, which issues the same
%% `erts_internal:dist_spawn_request/4` -- so this covers both surfaces.
spawn_request_probe(Node) ->
    case lists:member(Node, nodes()) of
        true ->
            spawn_precondition_lost;
        false ->
            Ref = spawn_request(Node, erlang, node, []),
            receive
                {spawn_reply, Ref, ok, Pid} ->
                    case {node(Pid) =:= Node, connected(Node)} of
                        {true, ok} -> spawn_connected_ok;
                        {false, _} -> spawn_ok_but_pid_is_not_on_peer;
                        {true, timeout} -> spawn_ok_but_not_connected
                    end;
                {spawn_reply, Ref, error, Reason} ->
                    {spawn_error, Reason}
            after ?SPAWN_REPLY_WAIT_MS ->
                spawn_no_reply
            end
    end.

%% `spawn_request/4` on an UNREACHABLE node still answers, with
%% `{spawn_reply, Ref, error, noconnection}`. This is the arm that must keep
%% working once a send/spawn to an unconnected node starts dialling: the
%% request has to survive a FAILED dial and still produce its reply.
ghost_probe() ->
    Ref = spawn_request(?GHOST, erlang, node, []),
    receive
        {spawn_reply, Ref, error, Reason} -> {ghost_error, Reason};
        {spawn_reply, Ref, ok, _Pid} -> ghost_unexpected_ok
    after ?SPAWN_REPLY_WAIT_MS ->
        ghost_no_reply
    end.
