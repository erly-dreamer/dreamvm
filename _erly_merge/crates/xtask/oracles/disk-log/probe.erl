#!/usr/bin/env escript
%% disk-log/probe.erl -- canonical-implementation probe for the
%% rizer-disk-log differential oracle.
%%
%% Reads one fixture path per line on stdin. The path's *basename*
%% selects which probe variant to run:
%%
%%   *.log    -- halt-log (and mnesia .DCL): open as halt_int, walk
%%               via disk_log:chunk/2, emit (count, sorted hex of
%%               term_to_binary per term, status).
%%   *.idx    -- raw .idx bytes; emit (cur_file, file_counters).
%%   *.siz    -- raw .siz bytes; emit (max_size, max_files).
%%   *.DCL    -- mnesia transaction log; same shape as *.log.
%%   <wrap>.1 -- one wrap-log segment file; same shape as *.log
%%               but read directly without disk_log:open (treat as
%%               a halt-log over the segment's bytes -- this only
%%               works because the per-entry framing is identical).
%%
%% On error, emits:
%%        <fixture>\terror:<reason>

-mode(compile).

main([]) ->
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
    Filename = filename:basename(Path),
    try
        case classify(Filename) of
            log -> emit_log(Path, Filename);
            wrap_seg -> emit_log(Path, Filename);
            idx -> emit_idx(Path, Filename);
            siz -> emit_siz(Path, Filename)
        end
    catch
        Class:Reason ->
            io:format("~s\terror:~999999p:~999999p~n",
                      [Filename, Class, Reason])
    end.

classify(Filename) ->
    case filename:extension(Filename) of
        ".log" -> log;
        ".DCL" -> log;
        ".idx" -> idx;
        ".siz" -> siz;
        _ ->
            %% Wrap-segment files are named "<base>.1", "<base>.2",
            %% etc. Treat any extension that parses as an integer
            %% as a wrap segment.
            case string:to_integer(filename:extension(Filename)) of
                {N, []} when N >= 1, N =< 65000 -> wrap_seg;
                _ -> log
            end
    end.

emit_log(Path, Filename) ->
    %% Wrap-segment files (`<base>.1`, `.2`, ...) share the same
    %% on-disk shape as halt-logs: an 8-byte file header followed
    %% by internal-format entry frames. Opening one as `type=halt`
    %% in `read_only` mode gives back the segment's terms verbatim
    %% (validated empirically against rizer-disk-log's parse).
    %% Read the file's status byte directly to surface
    %% closed/opened to the oracle (disk_log:open wraps and
    %% normalises this).
    {ok, Raw} = file:read_file(Path),
    Status = case Raw of
        <<1, 2, 3, 4, 99, 88, 77, 11, _/binary>> -> closed;
        <<1, 2, 3, 4, 6, 7, 8, 9, _/binary>> -> opened;
        _ -> unknown
    end,
    Name = make_ref(),
    {ok, Name} = disk_log:open([
        {name, Name},
        {file, Path},
        {type, halt},
        {format, internal},
        {mode, read_only}
    ]),
    try
        Terms = collect(Name, start, []),
        Hexes = lists:sort([bin_to_hex(term_to_binary(T)) || T <- Terms]),
        io:format("~s\tlog\t~s\t~b\t~s~n",
                  [Filename,
                   atom_to_list(Status),
                   length(Terms),
                   string:join(Hexes, ",")])
    after
        disk_log:close(Name)
    end.

collect(Log, Cont, Acc) ->
    case disk_log:chunk(Log, Cont) of
        eof -> lists:reverse(Acc);
        {NextCont, Terms} ->
            collect(Log, NextCont, lists:reverse(Terms) ++ Acc);
        {NextCont, Terms, _Bad} ->
            collect(Log, NextCont, lists:reverse(Terms) ++ Acc)
    end.

emit_idx(Path, Filename) ->
    {ok, Raw} = file:read_file(Path),
    {Version, CurF, Counts} = parse_idx(Raw),
    CountsCsv = string:join([integer_to_list(C) || C <- Counts], ","),
    io:format("~s\tidx\t~b\t~b\t~s~n",
              [Filename, Version, CurF, CountsCsv]).

parse_idx(<<0, 0:32, 2, CurF:32, Tail/binary>>) ->
    {2, CurF, parse_counters(Tail, 64)};
parse_idx(<<0, CurF:32, Tail/binary>>) ->
    {1, CurF, parse_counters(Tail, 32)};
parse_idx(<<CurF, Tail/binary>>) ->
    {0, CurF, parse_counters(Tail, 32)};
parse_idx(<<>>) ->
    {0, 0, []}.

parse_counters(<<>>, _W) -> [];
parse_counters(Bin, 64) when byte_size(Bin) >= 8 ->
    <<C:64, T/binary>> = Bin,
    [C | parse_counters(T, 64)];
parse_counters(Bin, 32) when byte_size(Bin) >= 4 ->
    <<C:32, T/binary>> = Bin,
    [C | parse_counters(T, 32)];
parse_counters(_, _) ->
    [].

emit_siz(Path, Filename) ->
    {ok, Raw} = file:read_file(Path),
    case Raw of
        <<2, MaxSize:64, MaxFiles:32>> ->
            io:format("~s\tsiz\t2\t~b\t~b~n",
                      [Filename, MaxSize, MaxFiles]);
        <<MaxSize:32, MaxFiles:32>> ->
            io:format("~s\tsiz\t1\t~b\t~b~n",
                      [Filename, MaxSize, MaxFiles]);
        _ ->
            io:format("~s\terror:bad_siz_length~n", [Filename])
    end.

bin_to_hex(B) when is_binary(B) ->
    lists:flatten([io_lib:format("~2.16.0b", [Byte])
                   || <<Byte:8>> <= B]).
