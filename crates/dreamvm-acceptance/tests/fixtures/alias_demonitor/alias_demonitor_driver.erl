%% Cross-node `{alias, demonitor}` differential driver.
%%
%% Run on a host node via `cluster rpc <host> alias_demonitor_driver <Fun>
%% --arg <Peer>`; the `<Peer>` node hosts a long-lived registered `responder`
%% that performs the remote half of each probe. The probe functions return a
%% plain term (only atoms / booleans -- no pids or refs) so the two runs (host =
%% DREAM vs host = C BEAM) render byte-identically and can be compared directly.
%%
%% All spawns here are LOCAL to their node (`spawn/3`, no node argument), so the
%% probes exercise only the cross-node SIGNAL primitives under test --
%% DOP_ALIAS_SEND (`Alias ! Msg`) and DOP_MONITOR_P / DOP_MONITOR_P_EXIT
%% (`monitor/2` + the DOWN) -- not cross-node spawn.
%%
%% OTP references:
%%   - alias / unalias: erts/emulator/beam/erl_alias.c; `erlang:alias/1`,
%%     `erlang:unalias/1`. A send to a deactivated alias is silently dropped
%%     at the receiver (erts/emulator/beam/erl_proc_sig_queue.c).
%%   - demonitor(Ref, [flush, info]): erts/emulator/beam/bif.c `demonitor_2`.
%%     `info` returns `false` when the monitor already fired (a 'DOWN' is/was in
%%     the queue); `flush` removes that 'DOWN' from the mailbox.
-module(alias_demonitor_driver).

-export([start_responder/0, responder/0, child_loop/0,
         connect_peer/1, alias_unalias_probe/1, demonitor_flush_probe/1]).

%% Force a dist connection to `Peer` and report `pong`/`pang`. Used by the test
%% harness to deterministically establish the DREAM<->C-BEAM connection before
%% the differential probes run: DREAM has no BEAM-triggered auto-connect (a `!`
%% to an unconnected node is dropped, not auto-dialled like OTP), so the probe's
%% first cross-node send would otherwise race the connect_all mesh. Driving this
%% from the real OTP node (`net_adm:ping/1` actively dials) makes the peer dial
%% in; DREAM accepts and the connection is then usable in BOTH directions.
connect_peer(Peer) ->
    net_adm:ping(Peer).

%% Idempotently start (and register) the `responder` helper on this node. The
%% peer's probe functions send their requests to `{responder, ThisNode}`.
start_responder() ->
    case whereis(responder) of
        undefined ->
            Pid = spawn(?MODULE, responder, []),
            register(responder, Pid),
            ok;
        _Pid ->
            already
    end.

%% The long-lived helper loop. Performs cross-node alias sends and spawns / kills
%% local children on behalf of a remote probe.
responder() ->
    receive
        {alias_send, Alias, Payload} ->
            %% `Alias` was minted on the REMOTE probe node; `!` routes the send
            %% back to it (DOP_ALIAS_SEND when the alias is remote).
            Alias ! Payload,
            responder();
        {spawn_child, From, Tag} ->
            Child = spawn(?MODULE, child_loop, []),
            From ! {child, Tag, Child},
            responder();
        {kill_child, Child} ->
            Child ! die,
            responder();
        stop ->
            ok;
        _Other ->
            responder()
    end.

%% A monitorable child: lives until told to die (a normal exit, so the DOWN
%% reason is `normal`).
child_loop() ->
    receive
        die -> ok
    end.

%% Leg 1 -- cross-node alias send + unalias drop (DOP_ALIAS_SEND).
%%
%% Runs on the alias OWNER node; `Peer` hosts the responder that sends to the
%% alias. The first send (alias active) must be delivered; after `unalias/1`
%% the second send (same alias, now deactivated) must be dropped.
%%
%% OTP 29.0.1 oracle: `{alias_probe, first, dropped}`.
alias_unalias_probe(Peer) ->
    Alias = alias([]),
    {responder, Peer} ! {alias_send, Alias, {alias_got, first}},
    R1 = receive {alias_got, X} -> X after 5000 -> timeout end,
    true = unalias(Alias),
    {responder, Peer} ! {alias_send, Alias, {alias_got, second}},
    R2 = receive {alias_got, Y} -> Y after 1500 -> dropped end,
    {alias_probe, R1, R2}.

%% Leg 2 -- cross-node demonitor(Ref, [flush, info]).
%%
%% Runs on the MONITORING node; `Peer` hosts the monitored child. Once the
%% child has exited and its 'DOWN' is queued, `demonitor(Ref, [flush, info])`
%% must report the monitor already fired (`info` -> false) and flush the 'DOWN'
%% out of the mailbox (so no 'DOWN' remains).
%%
%% OTP 29.0.1 oracle: `{demon_probe, false, false}`.
demonitor_flush_probe(Peer) ->
    Tag = make_ref(),
    {responder, Peer} ! {spawn_child, self(), Tag},
    case (receive {child, Tag, C} -> C after 5000 -> no_child end) of
        no_child ->
            {demon_probe, no_child, no_child};
        Child ->
            Ref = monitor(process, Child),
            {responder, Peer} ! {kill_child, Child},
            true = wait_down_queued(Ref, 100),
            FlushResult = demonitor(Ref, [flush, info]),
            HasDown = receive {'DOWN', Ref, process, _, _} -> true after 300 -> false end,
            {demon_probe, FlushResult, HasDown}
    end.

%% Poll the mailbox (without consuming) until the 'DOWN' for `Ref` is queued, so
%% the flush below is deterministic regardless of cross-node delivery latency.
wait_down_queued(_Ref, 0) ->
    false;
wait_down_queued(Ref, N) ->
    {messages, Msgs} = process_info(self(), messages),
    HasDown = lists:any(
        fun({'DOWN', R, process, _, _}) when R =:= Ref -> true;
           (_) -> false
        end, Msgs),
    case HasDown of
        true ->
            true;
        false ->
            timer:sleep(50),
            wait_down_queued(Ref, N - 1)
    end.
