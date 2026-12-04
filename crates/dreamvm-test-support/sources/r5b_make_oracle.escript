#!/usr/bin/env escript
%%! -noshell
%%
%% R5b distributed-application placement oracle generator (committed +
%% reproducible). ADR 0008 differential oracle for the 2-daemon placement
%% end-to-end: it captures what C BEAM does with the
%% IDENTICAL `{distributed, App, [n1, n2]}` + `sync_nodes` configuration the
%% DREAM 2-daemon acceptance probe boots, so DREAM's behaviour can be asserted
%% byte/term-for-term against the reference.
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
%% and the app's ebin on the code path. After both nodes synchronise, it asks
%% each `application:which_applications/0` whether `r5_dist_app` is running.
%%
%% OTP's `dist_ac` (kernel.erl::start_dist_ac/0 + dist_ac.erl:1067
%% find_start_node/4) elects the FIRST reachable node in `[N1, N2]` -- N1 -- as
%% the primary, so the app runs on N1 only and stays loaded-not-running on N2.
%% This is the exact rule DREAM's `dreamvm_dist_ac` mirrors.
%%
%% ## Output (the committed oracle)
%%
%%   fixtures/r5b/placement.oracle  -- an Erlang term file:
%%       {placement_oracle, [{n1, running}, {n2, loaded}]}.
%%
%% Determinism: the placement rule is positional (first reachable node in the
%% configured list wins), so re-running yields the identical term. The node
%% short-names (n1/n2) are normalised in the output so the host part (which
%% varies per CI box) never enters the committed bytes.
%%
%% Run against the mise-pinned OTP:
%%
%%   cd crates/dreamvm-test-support
%%   mise exec -- escript sources/r5b_make_oracle.escript
%%
%% IMPORTANT: requires the r5_dist_app `.beam` fixtures to be materialised in an
%% ebin dir; the escript builds that ebin from the committed
%% `fixtures/r5_dist_app*.beam` bytes + a generated `r5_dist_app.app`, exactly
%% the way the Rust acceptance harness does, so the oracle and the DREAM run
%% share one fixture provenance.

-mode(compile).
-compile(nowarn_deprecated_catch).

main(_) ->
    FixturesCrate = filename:dirname(filename:dirname(escript:script_name())),
    OutDir = filename:join([FixturesCrate, "fixtures", "r5b"]),
    ok = filelib:ensure_dir(filename:join(OutDir, "x")),

    %% Build the app's ebin from the committed .beam fixtures + a generated .app.
    Ebin = build_app_ebin(FixturesCrate),

    %% The controller must itself be distributed so peer nodes can be started
    %% and connected. Use a short name on localhost.
    Cookie = r5b_oracle_cookie,
    {ok, _} = net_kernel:start([r5b_ctl, shortnames]),
    erlang:set_cookie(node(), Cookie),

    Host = host(),
    N1 = list_to_atom("r5b_n1@" ++ Host),
    N2 = list_to_atom("r5b_n2@" ++ Host),

    %% The kernel env each node receives. Each node lists the OTHER as its
    %% mandatory sync peer; both share the same `distributed` placement list.
    Timeout = 15000,
    Env1 = kernel_env([N1, N2], [N2], Timeout),
    Env2 = kernel_env([N1, N2], [N1], Timeout),

    %% Start BOTH nodes concurrently. Each node's kernel blocks on the
    %% `sync_nodes` barrier waiting for the OTHER node, so they MUST come up in
    %% parallel -- a sequential start would deadlock the first node (it would
    %% time out waiting for a peer that has not been launched yet, exactly the
    %% ordering R5b's daemon boot-reorder solves). Spawn both `peer:start` calls
    %% and join them.
    {Peer1, Peer2} = start_both(N1, N2, Cookie, Ebin, Env1, Env2),

    try
        %% Both nodes are up and synchronised. Start the distributed app on BOTH
        %% (the AC routes the start through dist_ac, which elects the primary):
        %% on the standby node `ensure_all_started` returns `{ok, []}` and leaves
        %% the app loaded-not-running. This mirrors the DREAM daemon's
        %% post-sync_nodes `run_deferred_distributed_apps` pass on both nodes.
        _ = peer:call(Peer1, application, ensure_all_started, [r5_dist_app]),
        _ = peer:call(Peer2, application, ensure_all_started, [r5_dist_app]),
        %% Give dist_ac placement a moment to settle.
        {S1, S2} = await_app(Peer1, Peer2),
        Oracle = {placement_oracle, [{n1, S1}, {n2, S2}]},
        Header = io_lib:format("%% OTP (mise-pinned canonical): ~s~n", [read_otp_version()]),
        Term = io_lib:format("~tp.~n", [Oracle]),
        Bytes = unicode:characters_to_binary([Header, Term]),
        ok = file:write_file(filename:join(OutDir, "placement.oracle"), Bytes),
        io:format("R5b oracle written to ~s: ~p~n", [OutDir, Oracle])
    after
        _ = (catch peer:stop(Peer1)),
        _ = (catch peer:stop(Peer2))
    end.

%% kernel env arg list: distributed placement + this node's mandatory sync peer.
kernel_env(DistNodes, MandatoryPeers, Timeout) ->
    Distributed = [{r5_dist_app, DistNodes}],
    [{kernel,
      [{distributed, Distributed},
       {sync_nodes_mandatory, MandatoryPeers},
       {sync_nodes_timeout, Timeout}]}].

%% Start both nodes concurrently and join. Each node's sync_nodes barrier waits
%% for the other, so they must boot in parallel.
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

%% Start one distributed peer node with the given cookie, code path, and kernel
%% env. The env is passed via a sys.config written to a tmp file + `-config`,
%% mirroring how the DREAM daemons receive it (`--sys-config`).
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

%% Write a sys.config carrying the kernel env for one node.
write_sys_config(Name, Env) ->
    Path = filename:join(["/tmp", "r5b-oracle-" ++ Name ++ "-" ++ os:getpid()
                          ++ ".config"]),
    Bytes = unicode:characters_to_binary(io_lib:format("~tp.~n", [Env])),
    ok = file:write_file(Path, Bytes),
    Path.

%% Block until r5_dist_app is started on at least one node (placement settled),
%% bounded so a hang surfaces as an error rather than wedging the generator.
await_app(Peer1, Peer2) ->
    await_app(Peer1, Peer2, 60).

await_app(_P1, _P2, 0) ->
    %% Exhaustion raises: the caller binds the gated pair, so an {error, _}
    %% return would silently bind as oracle rows.
    erlang:error(placement_never_settled);
await_app(P1, P2, N) ->
    %% Gate on the committed disposition (primary running, standby loaded)
    %% and return the observation that passed, so the published rows are the
    %% gated pair rather than a later reread that can see a different
    %% placement if a node changes state in between.
    case Pair = {app_status(P1), app_status(P2)} of
        {running, loaded} -> Pair;
        _ ->
            timer:sleep(250),
            await_app(P1, P2, N - 1)
    end.

%% running | loaded | absent for r5_dist_app on a peer node.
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

%% Build the r5_dist_app ebin from the committed .beam fixtures + a .app file.
build_app_ebin(FixturesCrate) ->
    FixturesDir = filename:join(FixturesCrate, "fixtures"),
    Ebin = filename:join(["/tmp",
                          "r5b-oracle-ebin-" ++ os:getpid(),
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
    %% Short-name host: the part after @ in the controller node name.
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
