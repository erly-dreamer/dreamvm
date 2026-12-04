#!/usr/bin/env escript
%%! -noshell
%%
%% Outbound cross-node exit/2 / link/1 / unlink/1 differential oracle generator
%% (committed + reproducible). ADR 0008 differential reference for the live
%% 2-daemon exit/link/unlink end-to-end: it captures what C BEAM (the pinned OTP)
%% does for the IDENTICAL scenario the DREAM 2-daemon acceptance probe
%% drives, so DREAM's observable at each step can be asserted term-for-term
%% against the reference.
%%
%% ## What it does
%%
%% Boots TWO real distributed C BEAM nodes (via the `peer` module) with the
%% `dist_exit_link_drv` driver on the code path, starts the registered
%% coordinator on each, and drives the four steps -- ACTOR node N1 acting on a
%% TARGET pid on N2 -- recording the observable after each:
%%
%%   step 1 (exit2):    N1 does exit(TargetOnN2, kill); TARGET on N2 must die.
%%                      Observable: target_alive(Target) on N2 -> false.
%%   step 2 (link_die): N1's coordinator links TargetOnN2; the target exits
%%                      abnormally; N1's trap_exit coordinator must receive
%%                      {'EXIT', Target, Reason}. Observable: the Reason atom.
%%   step 3 (unlink):   N1 links then unlinks TargetOnN2 (ack drains); target
%%                      exits; N1 must NOT receive an EXIT. Observable: `none`.
%%   step 4 (nodedown): N1 links a fresh TargetOnN2; N2 is hard-killed; N1 must
%%                      receive {'EXIT', Target, noconnection}. Observable:
%%                      the Reason atom (`noconnection`).
%%
%% OTP refs (erts/emulator/beam/dist.c):
%%   exit2  -> erts_dsig_send_exit2  ({DOP_EXIT2, From, To, Reason})
%%   link   -> erts_dsig_send_link   ({DOP_LINK, Local, Remote})
%%   unlink -> erts_dsig_send_unlink ({DOP_UNLINK_ID, Id, Local, Remote})
%%   nodedown link-exit: erl_dist.erl / net_kernel connection-down delivers a
%%     `noconnection` exit over every dist link (erl_process.c link teardown).
%%
%% ## Output (the committed oracle)
%%
%%   fixtures/dist_exit_link/exit_link.oracle  -- an Erlang term file:
%%       {exit_link_oracle,
%%        [{exit2,    target_died},
%%         {link_die, boom},
%%         {unlink,   none},
%%         {nodedown, noconnection}]}.
%%
%% Determinism: each observable is a fixed OTP semantic on the normal path;
%% a bounded wait that misses its semantic yields a non-canonical capture,
%% which publish_oracle/2 rejects, so re-running writes the identical term.
%%
%% Run against the mise-pinned OTP:
%%
%%   cd crates/dreamvm-test-support
%%   mise exec -- escript sources/dist_exit_link_make_oracle.escript

-mode(compile).
-compile(nowarn_deprecated_catch).

%% dist_exit_link_drv's ?PHASE_TIMEOUT: every non-collect coordinator phase
%% owns this window before reporting its own outcome.
-define(DRV_PHASE_WINDOW, 10000).

main(_) ->
    FixturesCrate = filename:dirname(filename:dirname(escript:script_name())),
    OutDir = filename:join([FixturesCrate, "fixtures", "dist_exit_link"]),
    ok = filelib:ensure_dir(filename:join(OutDir, "x")),

    Ebin = build_drv_ebin(FixturesCrate),

    Cookie = delx_oracle_cookie,
    {ok, _} = net_kernel:start([delx_ctl, shortnames]),
    erlang:set_cookie(node(), Cookie),

    Host = host(),
    N1 = list_to_atom("delx_n1@" ++ Host),
    N2 = list_to_atom("delx_n2@" ++ Host),

    {Peer1, Peer2} = start_both(N1, N2, Cookie, Ebin),

    Steps =
        try
            %% Start the coordinator on both nodes and connect them.
            ok = peer:call(Peer1, dist_exit_link_drv, start, []),
            ok = peer:call(Peer2, dist_exit_link_drv, start, []),
            true = peer:call(Peer1, net_kernel, connect_node, [N2]),

            Exit2 = step_exit2(Peer1, Peer2),
            LinkDie = step_link_die(Peer1, Peer2),
            Unlink = step_unlink(Peer1, Peer2),
            Nodedown = step_nodedown(Peer1, Peer2, Cookie, Ebin),
            [{exit2, Exit2},
             {link_die, LinkDie},
             {unlink, Unlink},
             {nodedown, Nodedown}]
        catch C:R:St ->
            io:format(standard_error, "oracle failed: ~p:~p~n~p~n", [C, R, St]),
            erlang:error({oracle_failed, C, R})
        after
            _ = (catch peer:stop(Peer1)),
            _ = (catch peer:stop(Peer2))
        end,

    ok = publish_oracle(OutDir, Steps),
    ok.

%% Publish only a complete capture: a phase that timed out or observed
%% the wrong semantic would otherwise rewrite the committed reference
%% with invalid data. `unlink`'s `none` is the only valid absence.
publish_oracle(OutDir, Steps) ->
    case Steps of
        [{exit2, target_died},
         {link_die, boom},
         {unlink, none},
         {nodedown, noconnection}] ->
            ok;
        _ ->
            io:format(standard_error, "invalid oracle capture: ~p~n", [Steps]),
            erlang:error({invalid_oracle_capture, Steps})
    end,
    Header = io_lib:format("%% OTP (mise-pinned canonical): ~s~n", [read_otp_version()]),
    Term = io_lib:format("~tp.~n", [{exit_link_oracle, Steps}]),
    Bytes = unicode:characters_to_binary([Header, Term]),
    %% Stage then rename so an interrupted generation cannot truncate the
    %% committed oracle (the staged-publication guarantee the generic fixture
    %% producer in xtask gives its outputs).
    Tmp = filename:join(OutDir, "exit_link.oracle.tmp"),
    ok = file:write_file(Tmp, Bytes),
    ok = file:rename(Tmp, filename:join(OutDir, "exit_link.oracle")),
    io:format("dist_exit_link oracle written to ~s: ~p~n",
              [OutDir, {exit_link_oracle, Steps}]),
    ok.

%% step 1: N1 does exit(TargetOnN2, kill); target on N2 must die.
step_exit2(Peer1, Peer2) ->
    Target = peer:call(Peer2, dist_exit_link_drv, spawn_target, []),
    ok = drv_call(Peer1, exit_remote, [Target, kill], ?DRV_PHASE_WINDOW),
    case await(fun() ->
                   peer:call(Peer2, dist_exit_link_drv, target_alive, [Target])
                       =:= false
               end, 40) of
        ok -> target_died;
        {error, timeout} -> target_survived
    end.

%% step 2: N1 links TargetOnN2; target exits abnormally; N1 gets the EXIT.
step_link_die(Peer1, Peer2) ->
    ok = drv_call(Peer1, clear, [], ?DRV_PHASE_WINDOW),
    Target = peer:call(Peer2, dist_exit_link_drv, spawn_target, []),
    ok = drv_call(Peer1, link_remote, [Target], ?DRV_PHASE_WINDOW),
    %% Make the target exit abnormally with reason `boom`.
    ok = peer:call(Peer2, dist_exit_link_drv, kill_target, [Target]),
    drv_call(Peer1, collect_exit, [Target, 5000], 5000).

%% step 3: N1 links then unlinks; target exits; N1 must NOT get the EXIT.
step_unlink(Peer1, Peer2) ->
    ok = drv_call(Peer1, clear, [], ?DRV_PHASE_WINDOW),
    Target = peer:call(Peer2, dist_exit_link_drv, spawn_target, []),
    ok = drv_call(Peer1, link_remote, [Target], ?DRV_PHASE_WINDOW),
    ok = drv_call(Peer1, unlink_remote, [Target], ?DRV_PHASE_WINDOW),
    %% Give the UNLINK_ID/ACK handshake time to drain before the target dies.
    timer:sleep(500),
    ok = peer:call(Peer2, dist_exit_link_drv, kill_target, [Target]),
    %% kill_target/1 only queues the exit, so `none` from the collect below
    %% is trustworthy only once the target has actually died: a late EXIT
    %% could still be in flight while it lives. Confirm its death with the
    %% same bounded wait step_exit2/2 uses; a target alive past the bound
    %% makes the capture invalid, so the generation fails instead.
    case await(fun() ->
                   peer:call(Peer2, dist_exit_link_drv, target_alive, [Target])
                       =:= false
               end, 40) of
        ok -> ok;
        {error, timeout} ->
            io:format(standard_error, "unlink target still alive: ~p~n",
                      [Target]),
            erlang:error({unlink_target_still_alive, Target})
    end,
    drv_call(Peer1, collect_exit, [Target, 1500], 1500).

%% step 4: N1 links TargetOnN2; N2 is hard-killed; N1 gets noconnection EXIT.
step_nodedown(Peer1, Peer2, _Cookie, _Ebin) ->
    ok = drv_call(Peer1, clear, [], ?DRV_PHASE_WINDOW),
    Target = peer:call(Peer2, dist_exit_link_drv, spawn_target, []),
    ok = drv_call(Peer1, link_remote, [Target], ?DRV_PHASE_WINDOW),
    %% Hard-kill N2 (abrupt, like kill -9): the dist connection drops and N1's
    %% net_kernel delivers a `noconnection` exit over the dist link.
    catch peer:call(Peer2, erlang, halt, [0]),
    catch peer:stop(Peer2),
    drv_call(Peer1, collect_exit, [Target, 15000], 15000).

%% Coordinator-routed calls carry an explicit peer deadline 5000 ms ABOVE the
%% driver's own worst-case wait: the driver's `call/1` already spends the
%% phase window (Window) plus a 5000 ms reply grace before answering
%% `{error, coord_timeout}`, so a peer deadline of exactly Window + 5000
%% would race that instant instead of receiving it. `peer:call/4` would
%% expire at its 5000 ms default first and cut the phase off entirely.
drv_call(Peer, Fun, Args, Window) ->
    peer:call(Peer, dist_exit_link_drv, Fun, Args, Window + 10000).

%% --- node lifecycle (mirrors r6_make_oracle.escript) -----------------------

start_both(N1, N2, Cookie, Ebin) ->
    {ok, Peer1, N1} = start_node(N1, Cookie, Ebin),
    {ok, Peer2, N2} = start_node(N2, Cookie, Ebin),
    {Peer1, Peer2}.

start_node(Node, Cookie, Ebin) ->
    [Name, _Host] = string:split(atom_to_list(Node), "@"),
    Args = ["-setcookie", atom_to_list(Cookie), "-pa", Ebin],
    {ok, Peer, NodeName} =
        peer:start(#{name => list_to_atom(Name),
                     host => host(),
                     longnames => false,
                     args => Args,
                     wait_boot => 30000,
                     connection => standard_io}),
    {ok, Peer, NodeName}.

await(_Pred, 0) -> {error, timeout};
await(Pred, N) ->
    %% Let the predicate's own failures -- a failed peer:call/4 above all --
    %% propagate: a dead or unresponsive peer is an error to report, not
    %% "still alive" to retry for the whole bound. Only a successful call
    %% whose answer is not yet true retries.
    case Pred() of
        true -> ok;
        _ -> timer:sleep(250), await(Pred, N - 1)
    end.

build_drv_ebin(FixturesCrate) ->
    SrcDir = filename:join(FixturesCrate, "sources"),
    Ebin = filename:join(["/tmp", "delx-oracle-ebin-" ++ os:getpid()]),
    ok = filelib:ensure_dir(filename:join(Ebin, "x")),
    Src = filename:join(SrcDir, "dist_exit_link_drv.erl"),
    {ok, dist_exit_link_drv} = compile:file(Src, [{outdir, Ebin}, return_errors]),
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
