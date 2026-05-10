#!/usr/bin/env escript
%%! -noshell
main([Scenario, DestDir]) ->
    application:load(mnesia),
    application:set_env(mnesia, dir, DestDir),
    %% Raise the auto-promotion thresholds so a final dump_log
    %% does not also trigger ets2dcd (which rewrites DCD from
    %% the ETS view and *deletes* the DCL). Without this,
    %% disc_copies fixtures end up with all records consolidated
    %% into the DCD and no DCL on disk -- and the differential
    %% oracle never exercises the real DCL decode path.
    application:set_env(mnesia, dump_log_loaded_threshold, 1000000),
    application:set_env(mnesia, dump_log_write_threshold, 1000000),
    run(list_to_atom(Scenario), DestDir),
    ok.

run(schema_only, _DestDir) ->
    ok = mnesia:create_schema([node()]),
    ok = mnesia:start(),
    {atomic, ok} = mnesia:create_table(memcache, [
        {type, set},
        {ram_copies, [node()]},
        {attributes, [k, v]}
    ]),
    {atomic, ok} = mnesia:create_table(audit_trail, [
        {type, set},
        {disc_copies, [node()]},
        {attributes, [seq, who, what]}
    ]),
    %% No inserts: stop should leave schema.DAT plus an empty
    %% audit_trail.DCD/DCL pair (8-byte file headers only).
    mnesia:stop();

run(disc_copies_typical, _DestDir) ->
    ok = mnesia:create_schema([node()]),
    ok = mnesia:start(),
    {atomic, ok} = mnesia:create_table(accounts, [
        {type, set},
        {disc_copies, [node()]},
        {attributes, [id, name, balance]}
    ]),
    %% First batch: 5 writes -> populate ETS, then ets2dcd
    %% snapshots them into accounts.DCD.
    [ok = mnesia:dirty_write({accounts, N,
                              lists:flatten(io_lib:format("user~b", [N])),
                              N * 100})
     || N <- lists:seq(1, 5)],
    ok = mnesia_log:ets2dcd(accounts),
    %% Second batch: more writes + a delete. dump_log/0 then
    %% drains LATEST.LOG into accounts.DCL; with the auto-promote
    %% thresholds raised at the top of main/1, dump_log does not
    %% also trigger ets2dcd, so the DCL persists on disk after
    %% mnesia:stop().
    [ok = mnesia:dirty_write({accounts, N,
                              lists:flatten(io_lib:format("user~b", [N])),
                              N * 200})
     || N <- lists:seq(6, 10)],
    ok = mnesia:dirty_delete({accounts, 3}),
    %% (update_counter and clear_table op-shapes are exercised in
    %% rizer-mnesia's unit tests via synthesised DCLs; mnesia's
    %% dirty_update_counter requires a counter at record slot 3,
    %% which the accounts schema does not match.)
    mnesia:dump_log(),
    mnesia:stop();

run(disc_only_typical, _DestDir) ->
    ok = mnesia:create_schema([node()]),
    ok = mnesia:start(),
    {atomic, ok} = mnesia:create_table(blobs, [
        {type, set},
        {disc_only_copies, [node()]},
        {attributes, [k, v]}
    ]),
    [ok = mnesia:dirty_write({blobs, K,
                              list_to_binary(io_lib:format("blob-~b", [K]))})
     || K <- lists:seq(1, 8)],
    mnesia:stop();

run(bag_typical, _DestDir) ->
    ok = mnesia:create_schema([node()]),
    ok = mnesia:start(),
    {atomic, ok} = mnesia:create_table(tags, [
        {type, bag},
        {disc_copies, [node()]},
        {attributes, [resource, label]}
    ]),
    %% First batch (snapshot to DCD).
    [ok = mnesia:dirty_write({tags, R, L})
     || R <- [alpha, beta, gamma],
        L <- [red, green, blue]],
    ok = mnesia_log:ets2dcd(tags),
    %% Second batch (lands in DCL): more writes + a delete_object.
    ok = mnesia:dirty_write({tags, alpha, gold}),
    ok = mnesia:dirty_write({tags, delta, silver}),
    ok = mnesia:dirty_delete_object({tags, beta, green}),
    mnesia:dump_log(),
    mnesia:stop().
