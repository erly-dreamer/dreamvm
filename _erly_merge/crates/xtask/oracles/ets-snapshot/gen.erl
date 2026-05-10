#!/usr/bin/env escript
%%! -noshell
%%
%% gen_ets_snapshot_fixtures.erl -- generate ETS snapshot fixtures.
%%
%% Invoked as: escript <script> <scenario> <dest_dir>
%%
%% Scenarios:
%%   set_typical       -- set table, default options, 3 rows {1..3, value}.
%%   ordered_set_typical -- ordered_set, 3 rows, extended_info=[object_count,md5sum].
%%   bag_typical       -- bag table, 4 rows (some shared keys).
%%   empty_set         -- empty set table.
%%   named_table       -- named_table=true, 2 rows.

main([Scenario, DestDir]) ->
    ok = filelib:ensure_dir(DestDir ++ "/"),
    OutFile = filename:join(DestDir, "snapshot.ets"),
    %% Remove any prior file so regeneration is byte-deterministic.
    case file:delete(OutFile) of
        ok -> ok;
        {error, enoent} -> ok
    end,
    run(list_to_atom(Scenario), OutFile),
    ok.

run(set_typical, OutFile) ->
    Tab = ets:new(set_typical_table, [set, {keypos, 1}]),
    ets:insert(Tab, [{1, alpha}, {2, beta}, {3, gamma}]),
    ok = ets:tab2file(Tab, OutFile),
    ets:delete(Tab);

run(ordered_set_typical, OutFile) ->
    Tab = ets:new(ordered_set_typical_table,
                  [ordered_set, {keypos, 1}]),
    ets:insert(Tab, [{1, alpha}, {2, beta}, {3, gamma}]),
    ok = ets:tab2file(Tab, OutFile,
                      [{extended_info, [object_count, md5sum]}]),
    ets:delete(Tab);

run(bag_typical, OutFile) ->
    Tab = ets:new(bag_typical_table, [bag, {keypos, 1}]),
    ets:insert(Tab, [
        {one, alpha},
        {one, beta},
        {two, gamma},
        {three, delta}
    ]),
    ok = ets:tab2file(Tab, OutFile),
    ets:delete(Tab);

run(empty_set, OutFile) ->
    Tab = ets:new(empty_set_table, [set, {keypos, 1}]),
    ok = ets:tab2file(Tab, OutFile),
    ets:delete(Tab);

run(named_table, OutFile) ->
    Tab = ets:new(named_snapshot_table,
                  [set, named_table, {keypos, 1}]),
    ets:insert(Tab, [{key_a, value_1}, {key_b, value_2}]),
    ok = ets:tab2file(Tab, OutFile),
    ets:delete(Tab).
