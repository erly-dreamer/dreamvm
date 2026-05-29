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
    %% erly-mnesia's unit tests via synthesised DCLs; mnesia's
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
    mnesia:stop();

%% cstruct_fields exercises the eight typed #cstruct{} fields the
%% audit surfaced (load_order, access_mode, majority, local_content,
%% snmp, user_properties, frag_properties, storage_properties) plus
%% per-node storage classification (Cstruct::storage_for_node). No
%% rows are written: the schema-level cstruct *is* the fixture under
%% test, so the probe pins the typed fields and the per-node storage
%% map rather than record contents.
run(cstruct_fields, _DestDir) ->
    ok = mnesia:create_schema([node()]),
    ok = mnesia:start(),

    %% access_mode = read_only.
    {atomic, ok} = mnesia:create_table(ro, [
        {access_mode, read_only},
        {ram_copies, [node()]},
        {attributes, [k, v]}
    ]),

    %% Non-default load_order + majority. (OTP rejects majority and
    %% local_content on the *same* table -- {combine_error, ...} from
    %% mnesia_schema:verify_cstruct/1 -- so local_content rides its
    %% own table below.)
    {atomic, ok} = mnesia:create_table(props, [
        {load_order, 7},
        {majority, true},
        {disc_copies, [node()]},
        {attributes, [k, v]}
    ]),

    %% local_content = true.
    {atomic, ok} = mnesia:create_table(localc, [
        {local_content, true},
        {disc_copies, [node()]},
        {attributes, [k, v]}
    ]),

    %% user_properties + storage_properties. mnesia sorts both via
    %% lists:sort/1 (mnesia_schema.erl:863-865) before storing; the
    %% oracle pins the stored (sorted) shape.
    {atomic, ok} = mnesia:create_table(userprops, [
        {user_properties, [{owner, alice}, {ttl, 60}]},
        {storage_properties, [{ets, [compressed]}]},
        {ram_copies, [node()]},
        {attributes, [k, v]}
    ]),

    %% Fragmented table. mnesia_frag expands frag_properties into the
    %% full hash-state cstruct (base_table, foreign_key, hash_module,
    %% hash_state, n_fragments, node_pool) and creates `frag_frag2..4`
    %% subtables; the probe pins the base table's expanded
    %% frag_properties and the subtables fall out as ordinary tables.
    {atomic, ok} = mnesia:create_table(fragged, [
        {frag_properties, [{n_fragments, 4}, {node_pool, [node()]}]},
        {ram_copies, [node()]},
        {attributes, [k, v]}
    ]),

    %% Heterogeneous storage: disc_copies on the local node, ram_copies
    %% on a foreign node name. mnesia stores both lists in the cstruct
    %% without materialising the foreign replica, so this is a genuine
    %% OTP-written heterogeneous cstruct that exercises per-node
    %% classification: storage_for_node(nonode@nohost) -> disc_copies,
    %% storage_for_node(ghost@nohost) -> ram_copies, dominant ->
    %% disc_copies.
    {atomic, ok} = mnesia:create_table(hetero, [
        {disc_copies, [node()]},
        {ram_copies, ['ghost@nohost']},
        {attributes, [k, v]}
    ]),

    mnesia:stop().
