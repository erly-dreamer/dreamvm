#!/usr/bin/env escript
%%! -noshell
%%
%% Differential oracle probe for rizer-trace-events.
%%
%% Reads each trace fixture file passed on stdin (one path per line) and emits
%% one tab-separated summary line per fixture:
%%
%%   fixture_path \t frame_count \t drop_count \t tags_csv \t has_timestamps
%%
%% Reads the binary trace file format directly (Op:8 + Size:32/big + Body)
%% matching the canonical spec in dbg.erl read_term/2:
%%   Op=0: ETF term of Size bytes
%%   Op=1: drop count (no body)
%% Then decodes each ETF term and extracts the tag.

main([]) ->
    read_lines(standard_io);
main(_) ->
    read_lines(standard_io).

read_lines(Dev) ->
    case io:get_line(Dev, "") of
        eof -> ok;
        {error, _} -> ok;
        Line ->
            Path = string:trim(Line),
            case Path of
                "" -> read_lines(Dev);
                _ ->
                    process_fixture(Path),
                    read_lines(Dev)
            end
    end.

process_fixture(Path) ->
    case file:read_file(Path) of
        {error, Err} ->
            io:format(standard_error, "error reading ~s: ~p~n", [Path, Err]),
            io:format("~s\t0\t0\t\tfalse~n", [Path]);
        {ok, Bin} ->
            State = parse_frames(Bin, 0, Path, #{
                frame_count => 0,
                drop_count => 0,
                tags => sets:new([{version, 2}]),
                has_ts => false
            }),
            emit(Path, State)
    end.

%% Parse frames. Tracks byte-offset into the fixture so diagnostic
%% lines on stderr (unknown Op, ETF decode failure) carry enough
%% context for a human to find the offending bytes. Unknown ops and
%% ETF decode failures are surfaced loud (per resilience.md: data
%% fails loud, diagnostics log) but parsing continues -- the
%% differential oracle catches drift via stderr capture.
parse_frames(<<>>, _Offset, _Path, State) ->
    State;
parse_frames(<<Op:8, Size:32/big, Rest/binary>>, Offset, Path, State) ->
    HeaderSize = 5,
    case Op of
        0 ->
            case Rest of
                <<Body:Size/binary, Tail/binary>> ->
                    S1 = State#{frame_count => maps:get(frame_count, State) + 1},
                    BodyOffset = Offset + HeaderSize,
                    S2 = process_term_body(Body, BodyOffset, Path, S1),
                    parse_frames(Tail, BodyOffset + Size, Path, S2);
                _ ->
                    %% Truncated body -- stop.
                    io:format(standard_error,
                              "truncated_body:~s:offset:~w~n",
                              [Path, Offset]),
                    State#{frame_count => maps:get(frame_count, State) + 1}
            end;
        1 ->
            S1 = State#{
                frame_count => maps:get(frame_count, State) + 1,
                drop_count => maps:get(drop_count, State) + Size
            },
            parse_frames(Rest, Offset + HeaderSize, Path, S1);
        _ ->
            %% Unknown op -- surface a diagnostic and skip-and-continue.
            %% Heuristic: treat Size as the body-byte length (matching
            %% Op=0 framing). If the body fits, advance past it; if
            %% not, the trailing bytes are unparseable and we stop.
            io:format(standard_error,
                      "unknown_op:~w:offset:~w:size:~w~n",
                      [Op, Offset, Size]),
            case Rest of
                <<_:Size/binary, Tail/binary>> ->
                    parse_frames(Tail, Offset + HeaderSize + Size, Path, State);
                _ ->
                    State
            end
    end;
parse_frames(_, Offset, Path, State) ->
    %% Truncated header -- stop.
    io:format(standard_error,
              "truncated_header:~s:offset:~w~n",
              [Path, Offset]),
    State.

process_term_body(Body, Offset, Path, State) ->
    try binary_to_term(Body) of
        Term ->
            process_term(Term, State)
    catch
        Class:Reason ->
            %% Surface ETF decode failures loud so the differential
            %% oracle catches malformed frames rather than silently
            %% dropping them.
            io:format(standard_error,
                      "etf_decode_failed:~s:offset:~w:~p:~p~n",
                      [Path, Offset, Class, Reason]),
            State
    end.

process_term({trace, _Tracee, Tag, _} = _T, State) ->
    add_tag(atom_to_list(Tag), false, State);
process_term({trace, _Tracee, Tag, _, _} = _T, State) ->
    add_tag(atom_to_list(Tag), false, State);
process_term({trace, _Tracee, Tag, _, _, _} = _T, State) ->
    add_tag(atom_to_list(Tag), false, State);
process_term({trace_ts, _Tracee, Tag, _} = _T, State) ->
    add_tag(atom_to_list(Tag), true, State);
process_term({trace_ts, _Tracee, Tag, _, _} = _T, State) ->
    add_tag(atom_to_list(Tag), true, State);
process_term({trace_ts, _Tracee, Tag, _, _, _} = _T, State) ->
    add_tag(atom_to_list(Tag), true, State);
process_term({drop, N}, State) ->
    State#{drop_count => maps:get(drop_count, State) + N};
process_term({seq_trace, _, _}, State) ->
    add_tag("seq_trace", false, State);
process_term({seq_trace, _, _, _}, State) ->
    add_tag("seq_trace", true, State);
process_term(_, State) ->
    State.

add_tag(Tag, HasTs, State) ->
    Tags0 = maps:get(tags, State),
    Tags1 = sets:add_element(Tag, Tags0),
    OldHasTs = maps:get(has_ts, State),
    State#{tags => Tags1, has_ts => OldHasTs orelse HasTs}.

emit(Path, State) ->
    FrameCount = maps:get(frame_count, State),
    DropCount = maps:get(drop_count, State),
    Tags = lists:sort(sets:to_list(maps:get(tags, State))),
    HasTs = maps:get(has_ts, State),
    TagsCSV = string:join(Tags, ","),
    HasTsStr = case HasTs of true -> "true"; false -> "false" end,
    io:format("~s\t~w\t~w\t~s\t~s~n",
              [Path, FrameCount, DropCount, TagsCSV, HasTsStr]).
