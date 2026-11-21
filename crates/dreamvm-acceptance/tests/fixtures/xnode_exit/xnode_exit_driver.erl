%% Cross-node `exit/2` (DOP_EXIT2) differential driver -- NAMED + ALIASED targets.
%%
%% Run on a host node via `cluster rpc <host> xnode_exit_driver <Fun> --arg
%% <Peer>`; the `<Peer>` node hosts a long-lived registered `responder` that
%% spawns the remote target processes. Each probe function returns a plain term
%% (only atoms / booleans -- no pids or refs) so the two runs (host = DREAM vs
%% host = C BEAM) render byte-identically and can be compared directly.
%%
%% Both legs drive `erlang:exit/2` at a REMOTE target, exercising the outbound
%% exit-signal encode (DOP_EXIT2, op 8) plus the `From`-pid identity round-trip
%% (the trapping target asserts the `{'EXIT', From, Reason}` it receives carries
%% the genuine remote caller). This is the same this-node-identity-creation
%% round-trip the inbound-normalization fix (`router::normalize_inbound_payload`)
%% covers for nested payload terms -- here the round-tripped term is the `From`
%% pid stamped into the exit signal by the sender and observed by the remote
%% trapping target, plus (alias leg) the remote alias the sender targets.
%%
%% OTP references:
%%   - `erlang:exit/2`: erts/emulator/beam/bif.c `exit_2`. The first argument
%%     must be a pid, a port, OR a process alias (a reference returned by
%%     `alias/0,1`); a `{Name, Node}` registered-name tuple raises `badarg`
%%     (verified against OTP 29.0.1 -- exit/2 does NOT name-resolve like `!`).
%%   - A remote `exit/2` is delivered as a DOP_EXIT2 distribution signal
%%     (erts/emulator/beam/dist.c). A trapping target receives
%%     `{'EXIT', From, Reason}`; `From` is the (remote) caller's pid.
%%   - Process aliases: erts/emulator/beam/erl_alias.c. `exit(Alias, Reason)`
%%     routes the exit signal to the process the alias refers to, exactly like a
%%     send to the alias routes a message there.
-module(xnode_exit_driver).

-export([start_responder/0, responder/0, named_child/1, alias_child/1,
         kill_watcher/4, kill_victim/4,
         connect_peer/1, exit_named_probe/1, exit_alias_probe/1,
         kill_pid_trap_probe/1, kill_pid_notrap_probe/1, kill_alias_trap_probe/1]).

%% Force a dist connection to `Peer` and report `pong`/`pang`. Driven from the
%% real OTP node by the harness to deterministically establish the
%% DREAM<->C-BEAM connection before the differential probes run (DREAM has no
%% BEAM-triggered auto-connect; `net_adm:ping/1` on the OTP node actively dials).
connect_peer(Peer) ->
    net_adm:ping(Peer).

%% Idempotently start (and register) the `responder` helper on this node.
start_responder() ->
    case whereis(responder) of
        undefined ->
            register(responder, spawn(?MODULE, responder, [])),
            ok;
        _Pid ->
            already
    end.

%% The long-lived helper loop. Spawns the remote target processes on behalf of a
%% remote probe. `Reporter` is the probe pid on the OTHER node; the spawned
%% targets report their trapped exit straight back to it, so the probe observes
%% the cross-node exit signal directly.
responder() ->
    receive
        {spawn_named, Reporter, Tag} ->
            Child = spawn(?MODULE, named_child, [Reporter]),
            case whereis(xn_exit_target) of
                undefined -> ok;
                _ -> unregister(xn_exit_target)
            end,
            register(xn_exit_target, Child),
            Reporter ! {child, Tag, Child},
            responder();
        {make_alias_child, Reporter, Tag} ->
            spawn(?MODULE, alias_child, [{Reporter, Tag}]),
            responder();
        {spawn_kill_pair, Reporter, Tag, Trap, Via} ->
            spawn(?MODULE, kill_watcher, [Reporter, Tag, Trap, Via]),
            responder();
        stop ->
            ok;
        _Other ->
            responder()
    end.

%% A trap_exit child registered under a name. When a remote `exit(Child, Reason)`
%% arrives (DOP_EXIT2), it traps `{'EXIT', From, Reason}` and reports to the
%% remote probe whether `From` is the genuine remote caller and the reason.
named_child(Reporter) ->
    process_flag(trap_exit, true),
    receive
        {'EXIT', From, Reason} ->
            Reporter ! {named_exit_got, From =:= Reporter, Reason}
    after 8000 ->
        Reporter ! {named_exit_got, false, timeout}
    end.

%% A trap_exit child that mints a process alias, hands it to the remote probe,
%% and reports the exit it traps via that alias when the remote probe does
%% `exit(Alias, Reason)` (DOP_EXIT2 routed through the alias to this process).
alias_child({Reporter, Tag}) ->
    process_flag(trap_exit, true),
    Alias = alias([reply]),
    Reporter ! {alias_ready, Tag, Alias},
    receive
        {'EXIT', From, Reason} ->
            Reporter ! {alias_exit_got, From =:= Reporter, Reason}
    after 8000 ->
        Reporter ! {alias_exit_got, false, timeout}
    end.

%% Leg 1 -- cross-node `exit/2` to a remote process resolved by registered NAME.
%%
%% Runs on the EXITING node; `Peer` hosts the responder that spawns + registers
%% the trap_exit target and replies with its pid. The probe then does
%% `exit(Child, custom_named_reason)` -- a DOP_EXIT2 to the remote pid. The
%% target traps `{'EXIT', From, custom_named_reason}` and the probe asserts the
%% `From` is the genuine remote caller (identity round-trip) and the reason.
%%
%% OTP 29.0.1 oracle: `{exit_named_probe, true, custom_named_reason}`.
exit_named_probe(Peer) ->
    Tag = make_ref(),
    {responder, Peer} ! {spawn_named, self(), Tag},
    case (receive {child, Tag, C} -> C after 5000 -> no_child end) of
        no_child ->
            {exit_named_probe, no_child, no_child};
        Child ->
            exit(Child, custom_named_reason),
            receive
                {named_exit_got, FromOk, Reason} ->
                    {exit_named_probe, FromOk, Reason}
            after 8000 ->
                {exit_named_probe, false, timeout}
            end
    end.

%% Leg 2 -- cross-node `exit/2` to a remote ALIAS.
%%
%% Runs on the EXITING node; `Peer` hosts the responder that spawns a trap_exit
%% child which mints an alias and sends it back. The probe then does
%% `exit(Alias, custom_alias_reason)` -- a DOP_EXIT2 routed through the alias to
%% the aliased process. The target traps `{'EXIT', From, custom_alias_reason}`
%% and the probe asserts the `From` is the genuine remote caller and the reason.
%%
%% OTP 29.0.1 oracle: `{exit_alias_probe, true, custom_alias_reason}`.
exit_alias_probe(Peer) ->
    Tag = make_ref(),
    {responder, Peer} ! {make_alias_child, self(), Tag},
    case (receive {alias_ready, Tag, A} -> A after 5000 -> no_alias end) of
        no_alias ->
            {exit_alias_probe, no_alias, no_alias};
        Alias ->
            exit(Alias, custom_alias_reason),
            receive
                {alias_exit_got, FromOk, Reason} ->
                    {exit_alias_probe, FromOk, Reason}
            after 8000 ->
                {exit_alias_probe, false, timeout}
            end
    end.

%% A trap_exit watcher linked to a `kill_victim`. It reports the reason the
%% victim died with, as a process linked to it sees that reason.
kill_watcher(Reporter, Tag, Trap, Via) ->
    process_flag(trap_exit, true),
    Victim = spawn_link(?MODULE, kill_victim, [Reporter, Tag, Trap, Via]),
    receive
        {'EXIT', Victim, Reason} ->
            Reporter ! {kill_watch, Tag, Reason}
    after 8000 ->
        Reporter ! {kill_watch, Tag, timeout}
    end.

%% The victim of a remote `kill`: trapping exits or not as `Trap` says, it hands
%% the remote probe its pid or a fresh priority alias. A trapped `kill` would
%% arrive as a message, and the victim then exits with `survived`.
kill_victim(Reporter, Tag, Trap, Via) ->
    process_flag(trap_exit, Trap),
    Target = case Via of
                 pid -> self();
                 alias -> alias([priority])
             end,
    Reporter ! {kill_victim, Tag, Target},
    receive
        _ -> exit(survived)
    after 8000 ->
        exit(timeout)
    end.

%% Legs 3-5 -- cross-node `exit_signal(Target, kill, [priority])`.
%%
%% With the `priority` option an OTP sender emits `DOP_ALTACT_SIG_SEND` with
%% the exit and priority flags (and the alias flag for an alias target)
%% (`erts_dsig_send_exit2`, dist.c). Its receiver handles it as any other exit
%% signal (`erts_proc_sig_send_dist_exit` -> `handle_exit_signal`,
%% erl_proc_sig_queue.c): `kill` is untrappable, the victim dies with `killed`,
%% and the process linked to it sees `killed`.
%%
%% OTP 29.0.5 oracle: `{kill_probe, Trap, Via, killed}` for every leg.
kill_pid_trap_probe(Peer) -> kill_probe(Peer, true, pid).
kill_pid_notrap_probe(Peer) -> kill_probe(Peer, false, pid).
kill_alias_trap_probe(Peer) -> kill_probe(Peer, true, alias).

kill_probe(Peer, Trap, Via) ->
    Tag = make_ref(),
    {responder, Peer} ! {spawn_kill_pair, self(), Tag, Trap, Via},
    case (receive {kill_victim, Tag, T} -> T after 5000 -> no_victim end) of
        no_victim ->
            {kill_probe, Trap, Via, no_victim};
        Target ->
            true = erlang:exit_signal(Target, kill, [priority]),
            receive
                {kill_watch, Tag, Reason} ->
                    {kill_probe, Trap, Via, Reason}
            after 8000 ->
                {kill_probe, Trap, Via, timeout}
            end
    end.
