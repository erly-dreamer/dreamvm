#!/usr/bin/env escript
%%! -noshell
%%
%% R7 THREE-NODE distributed-application takeover-under-contention oracle
%% (committed + reproducible). The ADR 0008 differential reference for
%% `global:trans`-serialised takeover: it captures what C BEAM (the pinned OTP)
%% does when a three-node distributed application loses its primary, fails over,
%% regains the primary, and then has TWO nodes demand takeover at the same
%% instant.
%%
%% ## Why contention is the interesting step
%%
%% `application:takeover/2` routes to `dist_ac:takeover_application/2`
%% (`application.erl:630`), which wraps its `gen_server:call(dist_ac,
%% {takeover_application, ...})` in
%% `global:trans({dist_ac, self()}, Fun, Nodes)` (`dist_ac.erl:130-145`). The
%% cluster-wide lock is the ONLY thing preventing two nodes from concurrently
%% concluding that each of them should now host the application. If the lock
%% did not serialise, the natural failure is not an error -- it is TWO running
%% instances, silently, which is exactly the invariant a distributed
%% application exists to hold. So the oracle records the RUNNING COUNT after
%% concurrent takeovers, not which node happened to win: the winner is a race,
%% the count is the contract.
%%
%% ## Steps
%%
%%   step 1 (placement):  all three synced; dist_ac elects N1 (first in the
%%           configured list) -> running on N1, loaded on N2 and N3.
%%   step 2 (failover):   N1 is hard-killed; N2 (next in list order) wins the
%%           re-election -> running on N2, loaded on N3.
%%   step 3 (rejoin):     N1 is restarted with the identical config; its
%%           `sync_dacs` introduces it to the survivors.
%%   step 4 (contention): N1 and N3 BOTH call `application:takeover/2`
%%           concurrently. Recorded: how many nodes end up running the app.
%%
%% ## Output (the committed oracle)
%%
%%   fixtures/r7/takeover_contention.oracle -- an Erlang term file:
%%       {takeover_contention_oracle,
%%        [{placement,  [{n1, running}, {n2, loaded}, {n3, loaded}]},
%%         {failover,   [{n1, down},    {n2, running}, {n3, loaded}]},
%%         {contention, [{running_count, 1}]}]}.
%%
%% Run against the mise-pinned OTP:
%%
%%   cd crates/dreamvm-test-support
%%   mise exec -- escript sources/r7_make_oracle.escript

-mode(compile).
-compile(nowarn_deprecated_catch).

-define(APP, r5_dist_app).

main(_) ->
    FixturesCrate = filename:dirname(filename:dirname(escript:script_name())),
    OutDir = filename:join([FixturesCrate, "fixtures", "r7"]),
    ok = filelib:ensure_dir(filename:join(OutDir, "x")),

    Ebin = build_app_ebin(FixturesCrate),
    Cookie = r7_oracle_cookie,
    {ok, _} = net_kernel:start([r7_ctl, shortnames]),
    erlang:set_cookie(node(), Cookie),

    Host = host(),
    [N1, N2, N3] = [list_to_atom("r7_n" ++ integer_to_list(I) ++ "@" ++ Host)
                    || I <- [1, 2, 3]],
    All = [N1, N2, N3],
    Timeout = 20000,
    Env = fun(Self) -> kernel_env(All, All -- [Self], Timeout) end,

    %% --- step 1: boot all three + placement -------------------------------
    [P1, P2, P3] = start_all([{N1, Env(N1)}, {N2, Env(N2)}, {N3, Env(N3)}],
                             Cookie, Ebin),
    lists:foreach(fun(P) -> catch peer:call(P, application, ensure_all_started, [?APP]) end,
                  [P1, P2, P3]),
    ok = await(fun() -> status(P1) =:= running end, 120),
    Placement = [{n1, status(P1)}, {n2, status(P2)}, {n3, status(P3)}],
    io:format("R7 step1 placement: ~p~n", [Placement]),

    %% --- step 2: kill N1, observe failover to N2 --------------------------
    catch peer:call(P1, erlang, halt, [0]),
    %% Retirement must succeed before `down` is recorded. A successful halt
    %% can retire the standard-I/O peer controller itself, so stop answers
    %% ok or exits noproc; anything else is a generation error, not an
    %% observed state.
    ok = case catch peer:stop(P1) of
             ok -> ok;
             {'EXIT', noproc} -> ok;
             Other -> erlang:error({peer_stop_failed, P1, Other})
         end,
    ok = await(fun() -> status(P2) =:= running end, 160),
    Failover = [{n1, down}, {n2, status(P2)}, {n3, status(P3)}],
    io:format("R7 step2 failover: ~p~n", [Failover]),

    %% --- step 3: restart N1 -----------------------------------------------
    {ok, P1b, N1} = start_node(N1, Cookie, Ebin, Env(N1)),
    %% The restart's application start must succeed: passing the connectivity
    %% gate below with a failed start would observe a broken placement.
    {ok, _} = peer:call(P1b, application, ensure_all_started, [?APP]),
    %% Gate the rejoin itself (sync_dacs mesh + dist connections) instead of
    %% trusting a fixed sleep: the contention step below needs N1 and N3
    %% contending over a connected cluster. Unreached connectivity fails the
    %% generation rather than recording observations of a broken cluster.
    ok = await(fun() ->
                       Peers = peer:call(P1b, erlang, nodes, []),
                       lists:all(fun(N) -> lists:member(N, Peers) end, [N2, N3])
               end, 80),
    io:format("R7 step3 rejoin: ~p~n",
              [[{n1, status(P1b)}, {n2, status(P2)}, {n3, status(P3)}]]),

    %% --- step 4: CONCURRENT takeover from two nodes -----------------------
    %% Both calls run at once; `global:trans({dist_ac, self()}, ...)`
    %% serialises them. The recorded contract is the resulting running count.
    Self = self(),
    lists:foreach(
      fun({Tag, P}) ->
              spawn(fun() ->
                            R = (catch peer:call(P, application, takeover,
                                                 [?APP, permanent])),
                            Self ! {Tag, R}
                    end)
      end, [{t1, P1b}, {t3, P3}]),
    R1 = receive {t1, X1} -> X1 after 90000 -> timeout end,
    R3 = receive {t3, X3} -> X3 after 90000 -> timeout end,
    %% A missing or failed takeover reply leaves the running count
    %% meaningless, so reject it before counting. OTP answers
    %% {error, {already_running_locally, App}} when the caller already hosts
    %% the app, which still satisfies the single-runner contract recorded
    %% here (OTP 29.1.2 kernel/src/dist_ac.erl:337,456).
    lists:foreach(
      fun({Tag, Reply}) ->
              case Reply of
                  ok -> ok;
                  {error, {already_running_locally, ?APP}} -> ok;
                  Other -> erlang:error({takeover_reply_rejected, Tag, Other})
              end
      end, [{t1, R1}, {t3, R3}]),
    io:format("R7 step4 takeover replies: n1=~p n3=~p~n", [R1, R3]),
    timer:sleep(3000),

    Final = [{n1, status(P1b)}, {n2, status(P2)}, {n3, status(P3)}],
    RunningCount = length([N || {N, running} <- Final]),
    io:format("R7 step4 contention: ~p (running_count=~p)~n", [Final, RunningCount]),

    Oracle = {takeover_contention_oracle,
              [{placement, Placement},
               {failover, Failover},
               {contention, [{running_count, RunningCount}]}]},
    Header = io_lib:format("%% OTP (mise-pinned canonical): ~s~n", [read_otp_version()]),
    Term = io_lib:format("~tp.~n", [Oracle]),
    Bytes = unicode:characters_to_binary([Header, Term]),
    ok = file:write_file(filename:join(OutDir, "takeover_contention.oracle"), Bytes),
    io:format("R7 oracle written to ~s: ~p~n", [OutDir, Oracle]),

    lists:foreach(fun(P) -> catch peer:stop(P) end, [P1b, P2, P3]),
    ok.

kernel_env(DistNodes, MandatoryPeers, Timeout) ->
    [{kernel,
      [{distributed, [{?APP, DistNodes}]},
       {sync_nodes_mandatory, MandatoryPeers},
       {sync_nodes_timeout, Timeout}]}].

%% Boot every node concurrently: each blocks on the `sync_nodes` barrier until
%% its mandatory peers appear, so starting them one at a time would deadlock.
start_all(Specs, Cookie, Ebin) ->
    Self = self(),
    lists:foreach(
      fun({Node, Env}) ->
              spawn(fun() ->
                            R = try start_node(Node, Cookie, Ebin, Env)
                                catch C:E -> {error, {C, E}}
                                end,
                            Self ! {Node, R}
                    end)
      end, Specs),
    [begin
         receive
             {Node, {ok, Peer, Node}} -> Peer;
             {Node, Other} -> erlang:error({node_start_failed, Node, Other})
         after 120000 -> erlang:error({node_start_timeout, Node})
         end
     end || {Node, _} <- Specs].

start_node(Node, Cookie, Ebin, Env) ->
    [Name, _Host] = string:split(atom_to_list(Node), "@"),
    ConfigPath = write_sys_config(Name, Env),
    Args = ["-setcookie", atom_to_list(Cookie), "-pa", Ebin, "-config", ConfigPath],
    peer:start(#{name => list_to_atom(Name), host => host(), longnames => false,
                 args => Args, wait_boot => 60000, connection => standard_io}).

write_sys_config(Name, Env) ->
    Path = filename:join(["/tmp", "r7-oracle-" ++ Name ++ "-" ++ os:getpid() ++ ".config"]),
    Bytes = unicode:characters_to_binary(io_lib:format("~tp.~n", [Env])),
    ok = file:write_file(Path, Bytes),
    Path.

await(_Pred, 0) -> {error, timeout};
await(Pred, N) ->
    %% A raising predicate propagates: an observation error must surface as
    %% a generation failure, not retry until a generic timeout.
    case Pred() of
        true -> ok;
        _ -> timer:sleep(250), await(Pred, N - 1)
    end.

%% running | loaded | absent for the app on a peer node. Query failures
%% raise: a poll error must surface as a generation error, never masquerade
%% as a node state.
status(Peer) ->
    Running = peer:call(Peer, application, which_applications, []),
    case lists:keymember(?APP, 1, Running) of
        true -> running;
        false ->
            Loaded = peer:call(Peer, application, loaded_applications, []),
            case lists:keymember(?APP, 1, Loaded) of
                true -> loaded;
                false -> absent
            end
    end.

build_app_ebin(FixturesCrate) ->
    FixturesDir = filename:join(FixturesCrate, "fixtures"),
    Ebin = filename:join(["/tmp", "r7-oracle-ebin-" ++ os:getpid(), "r5_dist_app", "ebin"]),
    ok = filelib:ensure_dir(filename:join(Ebin, "x")),
    Beams = ["r5_dist_app", "r5_dist_app_sup", "r5_dist_app_server"],
    lists:foreach(fun(Stem) ->
                          {ok, _} = file:copy(filename:join(FixturesDir, Stem ++ ".beam"),
                                              filename:join(Ebin, Stem ++ ".beam"))
                  end, Beams),
    AppSpec = {application, ?APP,
               [{description, "R5b distributed-app placement fixture"},
                {vsn, "1.0.0"},
                {modules, [r5_dist_app, r5_dist_app_sup, r5_dist_app_server]},
                {registered, [r5_dist_app_sup, r5_dist_app_server]},
                {applications, [kernel, stdlib]},
                {mod, {r5_dist_app, []}}]},
    ok = file:write_file(filename:join(Ebin, "r5_dist_app.app"),
                         unicode:characters_to_binary(io_lib:format("~tp.~n", [AppSpec]))),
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
