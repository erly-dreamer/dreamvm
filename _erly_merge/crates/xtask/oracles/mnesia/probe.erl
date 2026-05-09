#!/usr/bin/env escript
%% mnesia/probe.erl -- canonical-implementation probe for the
%% rizer-mnesia differential oracle.
%%
%% Reads one mnesia data directory path per line on stdin.
%% For each directory: starts mnesia against it, enumerates the
%% schema, and emits one TSV line per (directory, table) pair:
%%
%%   <dir>\ttable\t<name>\t<type>\t<storage>\t<sorted-hex-of-records-csv>
%%
%% Plus one summary line per directory:
%%
%%   <dir>\tdir\t<table_count>\t<storage>:<has_dcd>:<has_dcl>:<has_dat> ...
%%
%% On error:
%%   <dir>\terror:<class>:<reason>

-mode(compile).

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
        io_lib:format("rizer-mnesia-probe-~b-~b-~b", [A, B, C])),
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

    %% Per-table emission.
    lists:foreach(
        fun(Tab) -> emit_table(Basename, Tab) end,
        [schema | Tables]),

    %% Directory-level summary uses the source directory, not the
    %% temp copy, so the oracle reflects what is committed.
    DirEntries = lists:sort(filelib:wildcard(filename:join(SrcPath, "*"))),
    Files = [filename:basename(P) || P <- DirEntries],
    io:format("~s\tdir\t~b\t~s~n",
              [Basename, length(Tables), string:join(Files, ",")]),
    mnesia:stop(),
    %% Clean up the temp copy.
    os:cmd("rm -rf " ++ TmpRoot).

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

bin_to_hex(B) when is_binary(B) ->
    lists:flatten([io_lib:format("~2.16.0b", [Byte])
                   || <<Byte:8>> <= B]).
