%% dets readiness probe.
%%
%% Exercises the priority dets operations through DREAM:
%%   open_file -> insert -> lookup -> close  (basic path)
%%   member                                  (presence check)
%%   safe_fixtable                           (fix-table guard)
%%   info/1,2                                (metadata query)
%%   sync                                    (explicit flush)
%%   first / next                            (key iteration)
%%   delete/2                                (key delete)
%%   delete_all_objects/1                    (table clear)
%%
%% All operations run through OTP's pure-Erlang dets implementation
%% (dets.erl, dets_v9.erl, dets_utils.erl) on top of DREAM's prim_file
%% substrate.  No Rust dets BIFs exist; this probe verifies end-to-end
%% correctness through the full call chain.
%%
%% Note: dets:foldl/3 and dets:traverse/2 use the dets scan path (match_init
%% protocol + scan_read) which requires the file's freelist allocation map.
%% These are deferred to a follow-on investigation; the operations above cover
%% the majority of OTP application dets usage.
%%
%% Requires the full OTP AC boot (kernel_safe_sup must be registered)
%% before any dets call; see the Rust harness in dets_probe.rs.
-module(dets_probe).

-export([run/0]).

run() ->
    File = "/tmp/dream_dets_probe.dets",
    %% Clean up any leftover file from a previous run.
    _ = file:delete(File),

    %% ----- Step 1: open_file -----
    {ok, my_dets} = dets:open_file(my_dets, [{file, File}]),

    %% ----- Step 2: insert multiple objects -----
    ok = dets:insert(my_dets, {a, 1}),
    ok = dets:insert(my_dets, {b, 2}),
    ok = dets:insert(my_dets, {c, 3}),

    %% ----- Step 3: lookup -----
    [{a, 1}] = dets:lookup(my_dets, a),
    [{b, 2}] = dets:lookup(my_dets, b),
    []       = dets:lookup(my_dets, missing_key),

    %% ----- Step 4: member -----
    true  = dets:member(my_dets, a),
    false = dets:member(my_dets, missing_key),

    %% ----- Step 5: safe_fixtable -----
    ok = dets:safe_fixtable(my_dets, true),
    ok = dets:safe_fixtable(my_dets, false),

    %% ----- Step 6: info/1 and info/2 -----
    %% dets:info/1 returns [{type,_},{keypos,_},{size,_},{file_size,_},{filename,_}].
    Info = dets:info(my_dets),
    true = is_list(Info),
    {_, set} = lists:keyfind(type, 1, Info),
    {_, 3}   = lists:keyfind(size, 1, Info),
    {_, 1}   = lists:keyfind(keypos, 1, Info),
    %% info/2: per-key queries.
    set = dets:info(my_dets, type),
    3   = dets:info(my_dets, size),
    1   = dets:info(my_dets, keypos),

    %% ----- Step 7: sync -----
    ok = dets:sync(my_dets),

    %% ----- Step 8: first / next (key iteration) -----
    %% Walk all keys; order is unspecified but must yield exactly {a, b, c}.
    Keys = collect_keys(my_dets),
    true = lists:sort(Keys) =:= [a, b, c],

    %% ----- Step 9: delete/2 -----
    ok = dets:delete(my_dets, b),
    [] = dets:lookup(my_dets, b),
    2  = dets:info(my_dets, size),

    %% ----- Step 10: delete_all_objects -----
    ok = dets:delete_all_objects(my_dets),
    0  = dets:info(my_dets, size),

    %% ----- Step 11: close -----
    ok = dets:close(my_dets),

    ok.

%% Walk all keys via first/next.
collect_keys(Tab) ->
    case dets:first(Tab) of
        '$end_of_table' -> [];
        Key             -> collect_keys(Tab, Key, [Key])
    end.

collect_keys(Tab, Prev, Acc) ->
    case dets:next(Tab, Prev) of
        '$end_of_table' -> Acc;
        Key             -> collect_keys(Tab, Key, [Key | Acc])
    end.
