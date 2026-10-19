#!/usr/bin/env escript
%%! -noshell
%%
%% Distributed mnesia (2-node) differential oracle generator (committed +
%% reproducible). ADR 0008 differential reference: captures what C BEAM (the
%% pinned OTP) does for the identical sequences the DREAM 2-daemon acceptance
%% probes drive in `crates/dreamvm-acceptance/tests/mnesia_dist.rs`.
%%
%% ## What it does
%%
%% Compiles `mnesia_dist_driver.erl` into a scratch ebin directory and drives
%% three scenarios across two real OTP `peer` nodes:
%%   1. `replicates`: spawn_request primitives, cluster formation, replicated
%%      ram_copies and disc_copies tables, transactions, dirty ops, storage types.
%%   2. `add_table_copy_partition`: online `add_table_copy`, master-node policies,
%%      sustained partition and heal convergence.
%%   3. `frag`: `mnesia_frag` fragmented table distributed across a 2-node
%%      `node_pool`, cross-node routing, and hash placement.
%%
%% ## Output (the committed oracle)
%%
%%   fixtures/mnesia_dist/mnesia_dist.oracle -- an Erlang term file stamped with
%%   the generating OTP version.
%%
%% Run against the mise-pinned OTP:
%%
%%   cd crates/dreamvm-test-fixtures
%%   mise exec -- escript sources/mnesia_dist_make_oracle.escript

-mode(compile).
-compile(nowarn_deprecated_catch).

main(_) ->
    FixturesCrate = filename:dirname(filename:dirname(escript:script_name())),
    CratesDir = filename:dirname(FixturesCrate),
    DriverSrc = filename:join([CratesDir, "dreamvm-acceptance", "tests", "fixtures", "mnesia_dist", "mnesia_dist_driver.erl"]),
    OutDir = filename:join([FixturesCrate, "fixtures", "mnesia_dist"]),
    ok = filelib:ensure_dir(filename:join(OutDir, "x")),

    Ebin = build_driver_ebin(DriverSrc),
    ScratchBase = filename:join(["/tmp", "mnesia-oracle-base-" ++ os:getpid()]),
    ok = filelib:ensure_dir(filename:join(ScratchBase, "x")),

    Cookie = mnesia_oracle_cookie,
    {ok, _} = net_kernel:start([mnesia_oracle_ctl, shortnames]),
    erlang:set_cookie(node(), Cookie),

    try
        Replicates = run_scenario_replicates(Ebin, ScratchBase, Cookie),
        AddTableCopy = run_scenario_add_table_copy_partition(Ebin, ScratchBase, Cookie),
        Frag = run_scenario_frag(Ebin, ScratchBase, Cookie),

        Oracle = {mnesia_dist_oracle,
                  [{replicates, Replicates},
                   {add_table_copy_partition, AddTableCopy},
                   {frag, Frag}]},

        OtpVsn = read_otp_version(),
        Bytes = unicode:characters_to_binary(
            io_lib:format("%% OTP (mise-pinned canonical): ~s~n~tp.~n", [OtpVsn, Oracle])
        ),
        ok = file:write_file(filename:join(OutDir, "mnesia_dist.oracle"), Bytes),
        io:format("mnesia_dist oracle written to ~s~n", [OutDir])
    after
        del_dir_r(Ebin),
        del_dir_r(ScratchBase)
    end,
    ok.

run_scenario_replicates(Ebin, Base, Cookie) ->
    Host = host(),
    N1 = list_to_atom("mddn1@" ++ Host),
    N2 = list_to_atom("mddn2@" ++ Host),
    {Peer1, Peer2} = start_both(N1, N2, Cookie, Ebin, Base),
    try
        true = peer:call(Peer1, net_kernel, connect_node, [N2]),

        SrDefaultRes = peer:call(Peer1, mnesia_dist_driver, sr_default, [N2]),
        SrDefault = case SrDefaultRes of
            {down, _, normal} -> down;
            Other1 -> Other1
        end,

        SrCustomRes = peer:call(Peer1, mnesia_dist_driver, sr_customtag, [N2]),
        SrCustom = case SrCustomRes of
            {custom_down, _, normal} -> custom_down;
            Other2 -> Other2
        end,

        [{ErpcRes, N2}] = peer:call(Peer1, mnesia_dist_driver, erpc_multicall, [N2]),
        RpcRes = case peer:call(Peer1, mnesia_dist_driver, rpc_multicall, [N2]) of
            {[N2], []} -> ok;
            OtherRpc -> OtherRpc
        end,

        ok = peer:call(Peer1, mnesia_dist_driver, start, []),
        ok = peer:call(Peer2, mnesia_dist_driver, start, []),
        {JoinRes, _} = peer:call(Peer1, mnesia_dist_driver, join, [N2]),

        ok = peer:call(Peer1, mnesia_dist_driver, make_ram, [both]),
        ok = peer:call(Peer2, mnesia_dist_driver, wait_tables, [ram]),

        ok = peer:call(Peer1, mnesia_dist_driver, twrite, [t, k1, v_from_n1]),
        {ok, V1} = peer:call(Peer2, mnesia_dist_driver, tread, [t, k1]),

        ok = peer:call(Peer2, mnesia_dist_driver, twrite, [t, k2, v_from_n2]),
        {ok, V2} = peer:call(Peer1, mnesia_dist_driver, tread, [t, k2]),

        ok = peer:call(Peer1, mnesia_dist_driver, dwrite, [t, k3, dirty_n1]),
        ok = await(fun() -> peer:call(Peer2, mnesia_dist_driver, dread, [t, k3]) =:= {ok, dirty_n1} end, 40),
        {ok, VDirty} = peer:call(Peer2, mnesia_dist_driver, dread, [t, k3]),

        ok = peer:call(Peer1, mnesia_dist_driver, sync_twrite, [t, k4, sync_n1]),
        {ok, VSync} = peer:call(Peer2, mnesia_dist_driver, tread, [t, k4]),

        ok = peer:call(Peer1, mnesia_dist_driver, schema_to_disc, []),
        ok = peer:call(Peer2, mnesia_dist_driver, schema_to_disc, []),
        ok = peer:call(Peer1, mnesia_dist_driver, make_disc_pair, [N1, N2]),
        ok = peer:call(Peer2, mnesia_dist_driver, wait_tables, [disc]),
        ok = peer:call(Peer1, mnesia_dist_driver, twrite, [d, dk1, disc_v1]),
        {ok, VDisc} = peer:call(Peer2, mnesia_dist_driver, tread, [d, dk1]),

        StorageT = peer:call(Peer1, mnesia_dist_driver, table_storage, [t, N1]),
        StorageT = peer:call(Peer2, mnesia_dist_driver, table_storage, [t, N2]),
        StorageD = peer:call(Peer1, mnesia_dist_driver, table_storage, [d, N1]),

        Tabs = peer:call(Peer1, mnesia_dist_driver, tables, []),
        true = lists:member(schema, Tabs),
        true = lists:member(d, Tabs),
        true = lists:member(t, Tabs),

        [{sr_default, SrDefault},
         {sr_customtag, SrCustom},
         {erpc_multicall, ErpcRes},
         {rpc_multicall, RpcRes},
         {join, JoinRes},
         {twrite_n1_read_n2, V1},
         {twrite_n2_read_n1, V2},
         {dwrite, VDirty},
         {sync_twrite, VSync},
         {twrite_disc, VDisc},
         {storage_t, StorageT},
         {storage_d, StorageD},
         {tables, Tabs}]
    after
        _ = (catch peer:stop(Peer1)),
        _ = (catch peer:stop(Peer2))
    end.

run_scenario_add_table_copy_partition(Ebin, Base, Cookie) ->
    Host = host(),
    N3 = list_to_atom("mddn3@" ++ Host),
    N4 = list_to_atom("mddn4@" ++ Host),
    {Peer1, Peer2} = start_both(N3, N4, Cookie, Ebin, Base),
    try
        true = peer:call(Peer1, net_kernel, connect_node, [N4]),
        ok = peer:call(Peer1, mnesia_dist_driver, start, []),
        ok = peer:call(Peer2, mnesia_dist_driver, start, []),
        {ok, _} = peer:call(Peer1, mnesia_dist_driver, join, [N4]),

        MakeLocalRes = peer:call(Peer1, mnesia_dist_driver, make_local, []),
        [N3] = peer:call(Peer1, mnesia_dist_driver, c_ram_nodes, []),
        ok = peer:call(Peer1, mnesia_dist_driver, cwrite, [pre, before_copy]),

        AddCopyRes = peer:call(Peer1, mnesia_dist_driver, add_copy, [N4, ram_copies]),
        ok = peer:call(Peer2, mnesia_dist_driver, wait_tables, [c]),
        NodesAfter = lists:sort(peer:call(Peer1, mnesia_dist_driver, c_ram_nodes, [])),
        true = (NodesAfter =:= lists:sort([N3, N4])),
        {ok, CreadPre} = peer:call(Peer2, mnesia_dist_driver, cread, [pre]),

        ok = peer:call(Peer1, mnesia_dist_driver, cwrite, [k1, from_n3]),
        {ok, CwriteN3ReadN4} = peer:call(Peer2, mnesia_dist_driver, cread, [k1]),
        ok = peer:call(Peer2, mnesia_dist_driver, cwrite, [k2, from_n4]),
        {ok, CwriteN4ReadN3} = peer:call(Peer1, mnesia_dist_driver, cread, [k2]),

        AlreadyExistsRes = peer:call(Peer1, mnesia_dist_driver, add_copy, [N4, ram_copies]),

        SetMasterAllRes = peer:call(Peer1, mnesia_dist_driver, set_master_all, [N3, N4]),
        SetMasterTabRes = peer:call(Peer1, mnesia_dist_driver, set_master_tab, [N3]),
        ClearMasterRes = peer:call(Peer1, mnesia_dist_driver, clear_master, []),

        %% Partition: stop Peer2 (N4). Then Peer1 reads k1 through the partition.
        _ = peer:stop(Peer2),
        ok = await(fun() -> peer:call(Peer1, mnesia_dist_driver, running_nodes, []) =:= [N3] end, 40),
        {ok, CreadPartition} = peer:call(Peer1, mnesia_dist_driver, cread, [k1]),

        %% Heal: restart N4 via start_node + start() + heal(N3) + add_copy + wait_tables + cread(k1).
        {ok, Peer2Healed, N4} = start_node(N4, Cookie, Ebin, Base),
        try
            true = peer:call(Peer1, net_kernel, connect_node, [N4]),
            ok = peer:call(Peer2Healed, mnesia_dist_driver, start, []),
            {ok, _} = peer:call(Peer2Healed, mnesia_dist_driver, heal, [N3]),
            ok = await(fun() ->
                peer:call(Peer1, mnesia_dist_driver, running_nodes, []) =:= lists:sort([N3, N4])
            end, 40),
            _Readd = peer:call(Peer2Healed, mnesia_dist_driver, add_copy, [N4, ram_copies]),
            ok = peer:call(Peer2Healed, mnesia_dist_driver, wait_tables, [c]),
            {ok, CreadHealed} = peer:call(Peer2Healed, mnesia_dist_driver, cread, [k1]),

            %% Post-heal write: cwrite(k3, post_heal) on Peer1 + cread(k3) on restarted peer.
            ok = peer:call(Peer1, mnesia_dist_driver, cwrite, [k3, post_heal]),
            {ok, CwritePostHeal} = peer:call(Peer2Healed, mnesia_dist_driver, cread, [k3]),

            [{make_local, MakeLocalRes},
             {add_copy, AddCopyRes},
             {cread_pre, CreadPre},
             {cwrite_n3_read_n4, CwriteN3ReadN4},
             {cwrite_n4_read_n3, CwriteN4ReadN3},
             {add_copy_again, AlreadyExistsRes},
             {set_master_all, SetMasterAllRes},
             {set_master_tab, SetMasterTabRes},
             {clear_master, ClearMasterRes},
             {cread_partition, CreadPartition},
             {cread_healed, CreadHealed},
             {cwrite_post_heal, CwritePostHeal}]
        after
            _ = (catch peer:stop(Peer2Healed))
        end
    after
        _ = (catch peer:stop(Peer1)),
        _ = (catch peer:stop(Peer2))
    end.

run_scenario_frag(Ebin, Base, Cookie) ->
    Host = host(),
    N5 = list_to_atom("mfdn1@" ++ Host),
    N6 = list_to_atom("mfdn2@" ++ Host),
    {Peer1, Peer2} = start_both(N5, N6, Cookie, Ebin, Base),
    try
        true = peer:call(Peer1, net_kernel, connect_node, [N6]),
        ok = peer:call(Peer1, mnesia_dist_driver, start, []),
        ok = peer:call(Peer2, mnesia_dist_driver, start, []),
        {ok, _} = peer:call(Peer1, mnesia_dist_driver, join, [N6]),

        MakeFragRes = peer:call(Peer1, mnesia_dist_driver, make_frag, [N5, N6]),
        FragDistRes = peer:call(Peer1, mnesia_dist_driver, frag_distribution, []),

        FragWriteRes = peer:call(Peer1, mnesia_dist_driver, frag_write, []),
        FragSumRes = peer:call(Peer2, mnesia_dist_driver, frag_sum, []),

        {match, _} = P7 = peer:call(Peer1, mnesia_dist_driver, frag_placement, [7]),
        {match, _} = P7Peer = peer:call(Peer2, mnesia_dist_driver, frag_placement, [7]),

        FragWriteOneRes = peer:call(Peer2, mnesia_dist_driver, frag_write_one, [99, 990]),
        {ok, FragReadOneVal} = peer:call(Peer1, mnesia_dist_driver, frag_read_one, [99]),
        {match, _} = P99 = peer:call(Peer1, mnesia_dist_driver, frag_placement, [99]),

        [{make_frag, MakeFragRes},
         {frag_distribution, FragDistRes},
         {frag_write, FragWriteRes},
         {frag_sum, FragSumRes},
         {frag_placement_7, element(1, P7)},
         {frag_placement_7_peer, element(1, P7Peer)},
         {frag_write_one_99, FragWriteOneRes},
         {frag_read_one_99, FragReadOneVal},
         {frag_placement_99, element(1, P99)}]
    after
        _ = (catch peer:stop(Peer1)),
        _ = (catch peer:stop(Peer2))
    end.

start_both(N1, N2, Cookie, Ebin, Base) ->
    {ok, Peer1, N1} = start_node(N1, Cookie, Ebin, Base),
    {ok, Peer2, N2} = start_node(N2, Cookie, Ebin, Base),
    {Peer1, Peer2}.

start_node(Node, Cookie, Ebin, Base) ->
    [Name, _Host] = string:split(atom_to_list(Node), "@"),
    Args = ["-setcookie", atom_to_list(Cookie), "-pa", Ebin, "-env", "MNESIA_DIST_BASE", Base],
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
    case (catch Pred()) of
        true -> ok;
        _ -> timer:sleep(250), await(Pred, N - 1)
    end.

build_driver_ebin(DriverSrc) ->
    Ebin = filename:join(["/tmp", "mnesia-dist-oracle-ebin-" ++ os:getpid()]),
    ok = filelib:ensure_dir(filename:join(Ebin, "x")),
    {ok, mnesia_dist_driver} = compile:file(DriverSrc, [{outdir, Ebin}, return_errors]),
    Ebin.

read_otp_version() ->
    Release = erlang:system_info(otp_release),
    Path = filename:join([code:root_dir(), "releases", Release, "OTP_VERSION"]),
    case file:read_file(Path) of
        {ok, Bytes} ->
            string:trim(binary_to_list(Bytes));
        {error, Reason} ->
            erlang:error({read_otp_version_failed, Path, Reason})
    end.

host() ->
    [_, H] = string:split(atom_to_list(node()), "@"),
    H.

del_dir_r(Dir) ->
    case file:list_dir(Dir) of
        {ok, Files} ->
            lists:foreach(fun(F) ->
                Path = filename:join(Dir, F),
                case filelib:is_dir(Path) of
                    true -> del_dir_r(Path);
                    false -> file:delete(Path)
                end
            end, Files),
            file:del_dir(Dir);
        {error, _} ->
            ok
    end.
