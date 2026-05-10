#!/usr/bin/env escript
%% ets-snapshot/probe.erl -- canonical-implementation probe for the
%% rizer-ets-snapshot differential oracle.
%%
%% Reads one path to a `.ets` fixture file per line on stdin. For each
%% path calls `ets:tabfile_info/1` and emits a TSV line:
%%
%%   <fixture_name>\t<name>\t<kind>\t<protection>\t<named_table>\t<keypos>\t<size>\t<major_version>\t<minor_version>\t<extended_info>\t<trailer_count>\t<trailer_md5_hex>
%%
%% where:
%%   fixture_name   = basename of the fixture directory
%%   name           = atom_to_list of the table name
%%   kind           = "set" | "bag" | "duplicate_bag" | "ordered_set"
%%   protection     = "public" | "protected" | "private"
%%   named_table    = "true" | "false"
%%   keypos         = integer
%%   size           = integer
%%   major_version  = integer (default 0 when absent)
%%   minor_version  = integer (default 0 when absent)
%%   extended_info  = comma-separated list of "object_count" and/or "md5sum" (empty string = none)
%%   trailer_count  = integer | "" (empty string = not present)
%%   trailer_md5_hex = 32-char hex string | "" (empty string = not present)
%%
%% On error:
%%   <fixture_name>\terror:<class>:<reason>

-mode(compile).

main([]) ->
    logger:set_primary_config(level, error),
    logger:set_handler_config(default, level, error),
    each_line().

each_line() ->
    case io:get_line('') of
        eof -> ok;
        Line ->
            handle(string:trim(Line, trailing, "\r\n")),
            each_line()
    end.

handle("") -> ok;
handle(EtsPath) ->
    FixtureName = filename:basename(filename:dirname(EtsPath)),
    try
        emit_oracle(EtsPath, FixtureName)
    catch
        Class:Reason:_Stack ->
            io:format("~s\terror:~999999p:~999999p~n",
                      [FixtureName, Class, Reason])
    end.

emit_oracle(EtsPath, FixtureName) ->
    case ets:tabfile_info(EtsPath) of
        {ok, InfoList} ->
            Name         = proplists:get_value(name, InfoList),
            Type         = proplists:get_value(type, InfoList),
            Protection   = proplists:get_value(protection, InfoList),
            NamedTable   = proplists:get_value(named_table, InfoList),
            Keypos       = proplists:get_value(keypos, InfoList),
            Size         = proplists:get_value(size, InfoList),
            %% tabfile_info/1 in OTP 24+ returns {version, {Major, Minor}}.
            %% Older code used major_version / minor_version separately.
            %% We handle both forms so the probe is OTP-version-robust.
            {MajorVersion, MinorVersion} = case proplists:get_value(version, InfoList) of
                {Maj, Min} -> {Maj, Min};
                undefined  ->
                    Maj2 = proplists:get_value(major_version, InfoList, 0),
                    Min2 = proplists:get_value(minor_version, InfoList, 0),
                    {Maj2, Min2}
            end,
            ExtInfo      = proplists:get_value(extended_info, InfoList, []),

            %% Extended info as comma-separated string.
            ExtInfoStr = case ExtInfo of
                []  -> "";
                _   -> string:join([atom_to_list(E) || E <- ExtInfo], ",")
            end,

            %% Read the trailer by opening the file as a disk_log and consuming
            %% items to find $end_of_table. ets:tabfile_info/1 does not expose
            %% the trailer directly; we read it from the raw file.
            {TrailerCount, TrailerMd5Hex} = read_trailer(EtsPath, ExtInfo),

            io:format("~s\t~s\t~s\t~s\t~s\t~w\t~w\t~w\t~w\t~s\t~s\t~s~n",
                      [FixtureName,
                       atom_to_list(Name),
                       atom_to_list(Type),
                       atom_to_list(Protection),
                       atom_to_list(NamedTable),
                       Keypos,
                       Size,
                       MajorVersion,
                       MinorVersion,
                       ExtInfoStr,
                       TrailerCount,
                       TrailerMd5Hex]);
        {error, Reason} ->
            io:format("~s\terror:tabfile_info:~999999p~n", [FixtureName, Reason])
    end.

%% Read the ETS file directly to extract the trailer.
%% Returns {CountStr, Md5HexStr} where each is "" when not present.
read_trailer(EtsPath, ExtInfo) ->
    case ExtInfo of
        [] ->
            {"", ""};
        _ ->
            LogName = make_ref(),
            case disk_log:open([{name, LogName},
                                 {file, EtsPath},
                                 {mode, read_only},
                                 {type, halt},
                                 {format, internal}]) of
                {ok, LogName} ->
                    Trailer = read_until_trailer(LogName, start),
                    disk_log:close(LogName),
                    Trailer;
                {repaired, LogName, _, _} ->
                    Trailer = read_until_trailer(LogName, start),
                    disk_log:close(LogName),
                    Trailer;
                _ ->
                    {"", ""}
            end
    end.

read_until_trailer(Log, Cont) ->
    case disk_log:chunk(Log, Cont) of
        eof ->
            {"", ""};
        {error, _} ->
            {"", ""};
        {NextCont, Terms} ->
            case find_trailer(Terms) of
                {found, Count, Md5Hex} ->
                    {Count, Md5Hex};
                not_found ->
                    read_until_trailer(Log, NextCont)
            end
    end.

find_trailer([]) ->
    not_found;
find_trailer([H | T]) ->
    case H of
        ['$end_of_table', InfoList] ->
            Count  = case proplists:get_value(count, InfoList) of
                undefined -> "";
                N         -> integer_to_list(N)
            end,
            Md5Hex = case proplists:get_value(md5, InfoList) of
                undefined -> "";
                Bin       -> binary_to_hex(Bin)
            end,
            {found, Count, Md5Hex};
        _ ->
            find_trailer(T)
    end.

binary_to_hex(Bin) ->
    lists:flatten([io_lib:format("~2.16.0b", [B]) || B <- binary_to_list(Bin)]).
