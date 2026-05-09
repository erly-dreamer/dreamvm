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
            State = parse_frames(Bin, #{
                frame_count => 0,
                drop_count => 0,
                tags => sets:new([{version, 2}]),
                has_ts => false
            }),
            emit(Path, State)
    end.

parse_frames(<<>>, State) ->
    State;
parse_frames(<<Op:8, Size:32/big, Rest/binary>>, State) ->
    case Op of
        0 ->
            case Rest of
                <<Body:Size/binary, Tail/binary>> ->
                    S1 = State#{frame_count => maps:get(frame_count, State) + 1},
                    S2 = process_term_body(Body, S1),
                    parse_frames(Tail, S2);
                _ ->
                    %% Truncated body -- stop.
                    State#{frame_count => maps:get(frame_count, State) + 1}
            end;
        1 ->
            S1 = State#{
                frame_count => maps:get(frame_count, State) + 1,
                drop_count => maps:get(drop_count, State) + Size
            },
            parse_frames(Rest, S1);
        _ ->
            %% Unknown op -- stop.
            State
    end;
parse_frames(_, State) ->
    %% Truncated header -- stop.
    State.

process_term_body(Body, State) ->
    try binary_to_term(Body) of
        Term ->
            process_term(Term, State)
    catch
        _:_ ->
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
