#!/usr/bin/env escript
%%! -noshell
%%
%% R6 distributed-application FAILOVER + TAKEOVER oracle generator (committed +
%% reproducible). ADR 0008 differential oracle for the multi-daemon failover/
%% takeover end-to-end: it captures what C BEAM does
%% with the IDENTICAL `{distributed, App, [n1, n2]}` + `sync_nodes` config the
%% DREAM acceptance probe boots, when the primary node is killed and then
%% brought back -- so DREAM's behaviour can be asserted term-for-term against
%% the reference at EACH step.
%%
%% ## What it does
%%
%% Boots TWO real distributed C BEAM nodes (via the `peer` module) with the
%% same `kernel` env both DREAM daemons get:
%%
%%   {distributed,           [{r5_dist_app, [N1, N2]}]}
%%   {sync_nodes_mandatory,  [<the other node>]}
%%   {sync_nodes_timeout,    <ms>}
%%
%% and the app's ebin on the code path (reusing the R5b `r5_dist_app` fixture).
%% Then it drives the three R6 steps and records placement after each:
%%
%%   step 1 (placement): both nodes synced; dist_ac elects N1 (first reachable
%%           in [N1, N2]) -> app RUNNING on N1, LOADED on N2.  (R5b baseline.)
%%   step 2 (failover):  N1 is hard-killed (`erlang:halt/1` -- abrupt, like a
%%           kill -9); N2 gets {nodedown, N1}; dist_ac's `restart_appl` re-runs
%%           find_start_node over the survivors and N2 (sole survivor) FAILS
%%           OVER -> app RUNNING on N2.
%%   step 3 (takeover):  N1 is restarted with the identical config; it rejoins;
%%           dist_ac on the returning higher-priority primary TAKES OVER -> app
%%           RUNNING on N1 again, stopped on N2 (LOADED).
%%
%% OTP refs: dist_ac.erl:621-651 (nodedown), :954-974 (restart_appls/
%% restart_appl re-election), :130/:325 (takeover_application), :1067
%% (find_start_node); application_controller.erl:1136-1166 (the
%% ac_change_application_req failover/takeover handler).
%%
%% ## Output (the committed oracle)
%%
%%   fixtures/r6/failover.oracle  -- an Erlang term file:
%%       {failover_oracle,
%%        [{placement, [{n1, running}, {n2, loaded}]},
%%         {failover,  [{n1, down},    {n2, running}]},
%%         {takeover,  [{n1, running}, {n2, loaded}]}]}.
%%
%% Determinism: the placement/failover rule is positional (first reachable node
%% in the configured list wins), so re-running yields the identical term modulo
%% the takeover step (see the note printed at generation time if takeover does
%% not settle deterministically -- the failover subset is always emitted).
%%
%% Run against the mise-pinned OTP:
%%
%%   cd crates/dreamvm-test-support
%%   mise exec -- escript sources/r6_make_oracle.escript

-mode(compile).
-compile(nowarn_deprecated_catch).

main(_) ->
    FixturesCrate = filename:dirname(filename:dirname(escript:script_name())),
    OutDir = filename:join([FixturesCrate, "fixtures", "r6"]),
    ok = filelib:ensure_dir(filename:join(OutDir, "x")),

    Ebin = build_app_ebin(FixturesCrate),

    Cookie = r6_oracle_cookie,
    {ok, _} = net_kernel:start([r6_ctl, shortnames]),
    erlang:set_cookie(node(), Cookie),

    Host = host(),
    N1 = list_to_atom("r6_n1@" ++ Host),
    N2 = list_to_atom("r6_n2@" ++ Host),

    Timeout = 15000,
    Env1 = kernel_env([N1, N2], [N2], Timeout),
    Env2 = kernel_env([N1, N2], [N1], Timeout),

    %% --- step 1: boot both + placement ------------------------------------
    {Peer1, Peer2} = start_both(N1, N2, Cookie, Ebin, Env1, Env2),
    Placement =
        try
            _ = peer:call(Peer1, application, ensure_all_started, [r5_dist_app]),
            _ = peer:call(Peer2, application, ensure_all_started, [r5_dist_app]),
            %% Gate on the committed disposition and publish the pair that
            %% passed, not a later reread that can see different placement.
            {S1, S2} = await_placement(Peer1, Peer2),
            [{n1, S1}, {n2, S2}]
        catch C1:R1 ->
            io:format(standard_error, "step1 failed: ~p:~p~n", [C1, R1]),
            erlang:error({placement_failed, C1, R1})
        end,
    io:format("R6 step1 placement: ~p~n", [Placement]),

    %% --- step 2: kill N1, observe failover to N2 --------------------------
    Failover =
        try
            %% Hard-kill N1 (abrupt, like kill -9): erlang:halt aborts the node
            %% so N2 receives {nodedown, N1} via net_kernel monitoring.
            catch peer:call(Peer1, erlang, halt, [0]),
            %% Retirement must succeed before `down` is recorded. A successful
            %% halt can retire the standard-I/O peer controller itself, so
            %% stop answers ok or exits noproc; anything else is a generation
            %% error, not an observed state.
            ok = case catch peer:stop(Peer1) of
                     ok -> ok;
                     {'EXIT', noproc} -> ok;
                     Other -> erlang:error({peer_stop_failed, Peer1, Other})
                 end,
            %% N2's dist_ac re-elects: it is the sole survivor -> failover.
            ok = await(fun() -> app_status(Peer2) =:= running end, 80),
            [{n1, down}, {n2, app_status(Peer2)}]
        catch C2:R2 ->
            io:format(standard_error, "step2 failed: ~p:~p~n", [C2, R2]),
            erlang:error({failover_failed, C2, R2})
        end,
    io:format("R6 step2 failover: ~p~n", [Failover]),

    %% --- step 3: restart N1, observe takeover -----------------------------
    %% Takeover requires the returning higher-priority node to actively
    %% reclaim the app (dist_ac:takeover_application/2 over global:trans).  In
    %% OTP this is driven by application:takeover/2 or dist_ac's sync_dacs on
    %% reconnect.  We attempt it and record the achievable result; if it does
    %% not settle within the window we emit the failover subset honestly.
    {Peer1b, Takeover} =
        try
            {ok, P1b, N1} = start_node(N1, Cookie, Ebin, Env1),
            _ = peer:call(P1b, application, ensure_all_started, [r5_dist_app]),
            %% Drive the explicit OTP takeover on the returning primary.
            _ = peer:call(P1b, application, takeover, [r5_dist_app, permanent]),
            case await(fun() ->
                           app_status(P1b) =:= running andalso
                               app_status(Peer2) =:= loaded
                       end, 80) of
                ok ->
                    {P1b, {ok, [{n1, app_status(P1b)}, {n2, app_status(Peer2)}]}};
                {error, timeout} ->
                    {P1b, {timeout, [{n1, app_status(P1b)}, {n2, app_status(Peer2)}]}}
            end
        catch C3:R3 ->
            io:format(standard_error, "step3 (takeover) failed: ~p:~p~n", [C3, R3]),
            {undefined, {error, {C3, R3}}}
        end,
    io:format("R6 step3 takeover: ~p~n", [Takeover]),

    %% --- assemble + write the oracle --------------------------------------
    Steps0 = [{placement, Placement}, {failover, Failover}],
    Steps = case Takeover of
                {ok, Tk} -> Steps0 ++ [{takeover, Tk}];
                _ ->
                    io:format(standard_error,
                              "NOTE: takeover did not settle deterministically "
                              "(~p); emitting failover subset only.~n", [Takeover]),
                    Steps0
            end,
    Oracle = {failover_oracle, Steps},
    Header = io_lib:format("%% OTP (mise-pinned canonical): ~s~n", [read_otp_version()]),
    Term = io_lib:format("~tp.~n", [Oracle]),
    Bytes = unicode:characters_to_binary([Header, Term]),
    ok = file:write_file(filename:join(OutDir, "failover.oracle"), Bytes),
    io:format("R6 oracle written to ~s: ~p~n", [OutDir, Oracle]),

    _ = (catch peer:stop(Peer1b)),
    _ = (catch peer:stop(Peer2)),
    ok.

kernel_env(DistNodes, MandatoryPeers, Timeout) ->
    Distributed = [{r5_dist_app, DistNodes}],
    [{kernel,
      [{distributed, Distributed},
       {sync_nodes_mandatory, MandatoryPeers},
       {sync_nodes_timeout, Timeout}]}].

start_both(N1, N2, Cookie, Ebin, Env1, Env2) ->
    Self = self(),
    Start = fun(N, Env) ->
                    try start_node(N, Cookie, Ebin, Env)
                    catch C:R -> {error, {C, R}}
                    end
            end,
    spawn(fun() -> Self ! {p1, Start(N1, Env1)} end),
    spawn(fun() -> Self ! {p2, Start(N2, Env2)} end),
    R1 = receive {p1, X1} -> X1 after 60000 -> {error, n1_timeout} end,
    R2 = receive {p2, X2} -> X2 after 60000 -> {error, n2_timeout} end,
    case {R1, R2} of
        {{ok, Peer1, N1}, {ok, Peer2, N2}} -> {Peer1, Peer2};
        Other -> erlang:error({node_start_failed, Other})
    end.

start_node(Node, Cookie, Ebin, Env) ->
    [Name, _Host] = string:split(atom_to_list(Node), "@"),
    ConfigPath = write_sys_config(Name, Env),
    Args = ["-setcookie", atom_to_list(Cookie),
            "-pa", Ebin,
            "-config", ConfigPath],
    {ok, Peer, NodeName} =
        peer:start(#{name => list_to_atom(Name),
                     host => host(),
                     longnames => false,
                     args => Args,
                     wait_boot => 30000,
                     connection => standard_io}),
    {ok, Peer, NodeName}.

write_sys_config(Name, Env) ->
    Path = filename:join(["/tmp", "r6-oracle-" ++ Name ++ "-" ++ os:getpid()
                          ++ ".config"]),
    Bytes = unicode:characters_to_binary(io_lib:format("~tp.~n", [Env])),
    ok = file:write_file(Path, Bytes),
    Path.

%% Poll a predicate until true or the attempt budget is exhausted. A raising
%% predicate propagates: an observation error must surface as a generation
%% failure, not retry until a generic timeout.
await(_Pred, 0) -> {error, timeout};
await(Pred, N) ->
    case Pred() of
        true -> ok;
        _ -> timer:sleep(250), await(Pred, N - 1)
    end.

%% Wait for the committed placement pair (primary running, standby loaded)
%% and return the observation that matched it, so what main/1 publishes is
%% exactly the gated pair.
await_placement(P1, P2) -> await_placement(P1, P2, 60).

await_placement(_P1, _P2, 0) ->
    %% Exhaustion raises: the caller binds the gated pair, so an {error, _}
    %% return would silently bind as oracle rows.
    erlang:error(placement_never_settled);
await_placement(P1, P2, N) ->
    case Pair = {app_status(P1), app_status(P2)} of
        {running, loaded} -> Pair;
        _ ->
            timer:sleep(250),
            await_placement(P1, P2, N - 1)
    end.

%% running | loaded | absent for r5_dist_app on a peer node. Query failures
%% raise: a poll error must surface as a generation error, never masquerade
%% as a node state.
app_status(Peer) ->
    Running = peer:call(Peer, application, which_applications, []),
    case lists:keymember(r5_dist_app, 1, Running) of
        true -> running;
        false ->
            Loaded = peer:call(Peer, application, loaded_applications, []),
            case lists:keymember(r5_dist_app, 1, Loaded) of
                true -> loaded;
                false -> absent
            end
    end.

build_app_ebin(FixturesCrate) ->
    FixturesDir = filename:join(FixturesCrate, "fixtures"),
    Ebin = filename:join(["/tmp",
                          "r6-oracle-ebin-" ++ os:getpid(),
                          "r5_dist_app", "ebin"]),
    ok = filelib:ensure_dir(filename:join(Ebin, "x")),
    Beams = ["r5_dist_app", "r5_dist_app_sup", "r5_dist_app_server"],
    lists:foreach(
      fun(Stem) ->
              Src = filename:join(FixturesDir, Stem ++ ".beam"),
              Dst = filename:join(Ebin, Stem ++ ".beam"),
              {ok, _} = file:copy(Src, Dst)
      end, Beams),
    AppSpec = {application, r5_dist_app,
               [{description, "R5b distributed-app placement fixture"},
                {vsn, "1.0.0"},
                {modules, [r5_dist_app, r5_dist_app_sup, r5_dist_app_server]},
                {registered, [r5_dist_app_sup, r5_dist_app_server]},
                {applications, [kernel, stdlib]},
                {mod, {r5_dist_app, []}}]},
    AppBytes = unicode:characters_to_binary(io_lib:format("~tp.~n", [AppSpec])),
    ok = file:write_file(filename:join(Ebin, "r5_dist_app.app"), AppBytes),
    Ebin.

host() ->
    [_, H] = string:split(atom_to_list(node()), "@"),
    H.

read_otp_version() ->
    Release = erlang:system_info(otp_release),
    Path = filename:join([code:root_dir(), "releases", Release, "OTP_VERSION"]),
    case file:read_file(Path) of
        {ok, Bytes} ->
            string:trim(binary_to_list(Bytes));
        {error, Reason} ->
            erlang:error({read_otp_version_failed, Path, Reason})
    end.
