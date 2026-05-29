#!/usr/bin/env escript
%% mnesia/probe.erl -- canonical-implementation probe for the
%% erly-mnesia differential oracle.
%%
%% Reads one mnesia data directory path per line on stdin.
%% For each directory: starts mnesia against it, enumerates the
%% schema, and emits one TSV line per (directory, table) pair:
%%
%%   <dir>\ttable\t<name>\t<type>\t<storage>\t<sorted-hex-of-records-csv>
%%
%% One #cstruct{} typed-field line per (directory, user table):
%%
%%   <dir>\tcstruct\t<name>\t<access_mode>\t<load_order>\t<majority>
%%        \t<local_content>\t<snmp_hex>\t<user_hex>\t<frag_hex>
%%        \t<storage_props_hex>
%%
%%   where the four *_hex fields are term_to_binary/1 of the
%%   corresponding open-shape field (snmp ustruct, user_properties,
%%   frag_properties, storage_properties), hex-encoded; the scalar
%%   fields are mnesia:table_info/2 values rendered with ~p.
%%
%% One per-node storage-class line per (directory, user table, node)
%% for every node appearing in any of the table's replica lists,
%% mirroring mnesia_lib:storage_type_at_node/2 (the public form of
%% cs_to_storage_type/2 that Cstruct::storage_for_node mirrors):
%%
%%   <dir>\tnode\t<name>\t<node>\t<storage_class>
%%
%% Plus one summary line per directory:
%%
%%   <dir>\tdir\t<table_count>\t<storage>:<has_dcd>:<has_dcl>:<has_dat> ...
%%
%% On error:
%%   <dir>\terror:<class>:<reason>

-mode(compile).
%% `catch mnesia:stop()` below is a deliberate best-effort cleanup of
%% any prior instance; OTP 29 deprecates the bare `catch` form but the
%% intent (swallow any error, keep going) is exactly what bare catch
%% expresses here. Silence the deprecation rather than reshape it into
%% a try/catch that reads less clearly for a fire-and-forget stop.
-compile(nowarn_deprecated_catch).

main([]) ->
    %% Silence mnesia's INFO reports so probe stdout is exclusively
    %% our TSV. INFO from `mnesia:start/0` and friends would otherwise
    %% interleave with the per-table lines.
    logger:set_primary_config(level, error),
    logger:set_handler_config(default, level, error),
    each_line().

each_line() ->
    case io:get_line('') of
        eof -> ok;
        Line ->
            handle(strip_eol(Line)),
            each_line()
    end.

strip_eol(L) -> string:trim(L, trailing, "\r\n").

handle("") -> ok;
handle(Path) ->
    Basename = filename:basename(Path),
    try
        probe_directory(Path, Basename)
    catch
        Class:Reason:_Stack ->
            io:format("~s\terror:~999999p:~999999p~n",
                      [Basename, Class, Reason])
    end.

probe_directory(SrcPath, Basename) ->
    %% Mnesia rewrites parts of its data directory at startup
    %% (LATEST.LOG truncation, DECISION_TAB.LOG rewrite, optional
    %% ets2dcd flushes). Operating on the committed fixtures
    %% directly would mutate them across probe runs and surface
    %% as a flapping git diff. Copy the fixture to a temp dir
    %% first; mnesia is free to mutate the copy.
    {A, B, C} = os:timestamp(),
    TmpRoot = filename:join("/tmp",
        io_lib:format("erly-mnesia-probe-~b-~b-~b", [A, B, C])),
    ok = filelib:ensure_dir(filename:join(TmpRoot, "x")),
    Path = filename:join(TmpRoot, Basename),
    ok = filelib:ensure_dir(filename:join(Path, "x")),
    copy_dir(SrcPath, Path),

    %% Stop any prior mnesia instance and clear the application
    %% env so the directory swap takes effect.
    catch mnesia:stop(),
    application:unload(mnesia),
    application:load(mnesia),
    application:set_env(mnesia, dir, Path),

    ok = mnesia:start(),
    %% Wait for tables we know about.
    Tables = mnesia:system_info(tables) -- [schema],
    [mnesia:wait_for_tables([T], 5000) || T <- Tables],

    %% Per-table emission. `table` lines cover schema + every user
    %% table; the `cstruct` (typed fields) and `node` (per-node
    %% storage class) lines are user-table only -- the schema table's
    %% own cstruct is mnesia-internal and not what erly_mnesia decodes
    %% into the user-facing Schema.
    lists:foreach(
        fun(Tab) -> emit_table(Basename, Tab) end,
        [schema | Tables]),
    lists:foreach(
        fun(Tab) ->
            emit_cstruct(Basename, Tab),
            emit_nodes(Basename, Tab)
        end,
        Tables),

    %% Directory-level summary uses the source directory, not the
    %% temp copy, so the oracle reflects what is committed.
    DirEntries = lists:sort(filelib:wildcard(filename:join(SrcPath, "*"))),
    Files = [filename:basename(P) || P <- DirEntries],
    io:format("~s\tdir\t~b\t~s~n",
              [Basename, length(Tables), string:join(Files, ",")]),
    mnesia:stop(),
    %% Clean up the temp copy.
    file:del_dir_r(TmpRoot).

copy_dir(Src, Dst) ->
    {ok, Entries} = file:list_dir(Src),
    lists:foreach(
        fun(Name) ->
            S = filename:join(Src, Name),
            D = filename:join(Dst, Name),
            {ok, _} = file:copy(S, D)
        end, Entries).

emit_table(Basename, Tab) ->
    Type = mnesia:table_info(Tab, type),
    Storage = mnesia:table_info(Tab, storage_type),
    %% The schema table is mnesia-internal; iterating its rows
    %% via dirty_match_object/1 panics on the wild pattern. We
    %% list the schema row in the per-fixture summary; record
    %% extraction is meaningful for user tables only.
    Records = case {Tab, Storage} of
        {schema, _} -> [];
        {_, unknown} -> [];
        _ -> mnesia:dirty_match_object(mnesia:table_info(Tab, wild_pattern))
    end,
    Hexes = lists:sort([bin_to_hex(term_to_binary(R)) || R <- Records]),
    io:format("~s\ttable\t~s\t~s\t~s\t~s~n",
              [Basename,
               atom_to_list(Tab),
               atom_to_list(Type),
               atom_to_list(Storage),
               string:join(Hexes, ",")]).

%% Emit the eight audit-added typed #cstruct{} fields. The four
%% open-shape fields (snmp, user_properties, frag_properties,
%% storage_properties) are pinned as term_to_binary/1 hex so the
%% oracle compares the exact stored term; erly_mnesia re-encodes its
%% decoded Term through erly_etf and must produce identical bytes.
%% The scalar fields are rendered with ~p (read_write / read_only,
%% an integer, true / false).
emit_cstruct(Basename, Tab) ->
    AccessMode = mnesia:table_info(Tab, access_mode),
    LoadOrder = mnesia:table_info(Tab, load_order),
    Majority = mnesia:table_info(Tab, majority),
    LocalContent = mnesia:table_info(Tab, local_content),
    Snmp = mnesia:table_info(Tab, snmp),
    UserProps = mnesia:table_info(Tab, user_properties),
    FragProps = mnesia:table_info(Tab, frag_properties),
    StorageProps = mnesia:table_info(Tab, storage_properties),
    io:format("~s\tcstruct\t~s\t~p\t~p\t~p\t~p\t~s\t~s\t~s\t~s~n",
              [Basename,
               atom_to_list(Tab),
               AccessMode,
               LoadOrder,
               Majority,
               LocalContent,
               bin_to_hex(term_to_binary(Snmp)),
               bin_to_hex(term_to_binary(UserProps)),
               bin_to_hex(term_to_binary(FragProps)),
               bin_to_hex(term_to_binary(StorageProps))]).

%% Emit one per-node storage-class line for every node that appears
%% in any of the table's replica lists. mnesia_lib:storage_type_at_node/2
%% is OTP's authoritative per-node classifier (the public form of
%% cs_to_storage_type/2); Cstruct::storage_for_node mirrors it exactly,
%% so the oracle pins OTP's answer per node and the differential test
%% calls storage_for_node for the same nodes.
emit_nodes(Basename, Tab) ->
    Ram = mnesia:table_info(Tab, ram_copies),
    Disc = mnesia:table_info(Tab, disc_copies),
    DiscOnly = mnesia:table_info(Tab, disc_only_copies),
    Nodes = lists:usort(Ram ++ Disc ++ DiscOnly),
    lists:foreach(
        fun(Node) ->
            Class = mnesia_lib:storage_type_at_node(Node, Tab),
            io:format("~s\tnode\t~s\t~s\t~p~n",
                      [Basename, atom_to_list(Tab),
                       atom_to_list(Node), Class])
        end,
        Nodes).

bin_to_hex(B) when is_binary(B) ->
    lists:flatten([io_lib:format("~2.16.0b", [Byte])
                   || <<Byte:8>> <= B]).
