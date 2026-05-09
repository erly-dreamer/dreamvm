#!/usr/bin/env escript
%% appup_probe.erl -- Erlang side of the rizer-appup fixture generator.
%%
%% Reads from stdin a series of lines. Each line is:
%%   <description>\t<path-to-appup-source-file>
%%
%% For each line the probe:
%%   1. Calls file:consult/1 on the path to parse the .appup Erlang term.
%%   2. Encodes the result (a list with one term) as ETF via term_to_binary/1.
%%   3. Emits one output line:
%%        <description>\t<etf_hex>
%%      where etf_hex is the hex-encoded bytes from term_to_binary(Term).
%%
%% If file:consult/1 returns an error or the result is not a single-term
%% list, emits:
%%   <description>\terror:<reason>
%%
%% See ADR 0008 for the oracle discipline.

-mode(compile).

main([]) ->
    process_lines().

process_lines() ->
    case io:get_line('') of
        eof ->
            ok;
        Line0 ->
            Line = strip_eol(Line0),
            handle_line(Line),
            process_lines()
    end.

handle_line(Line) ->
    case string:split(Line, "\t") of
        [Desc, Path] ->
            handle_input(Desc, Path);
        _ ->
            io:format("error: malformed input line: ~p~n", [Line])
    end.

handle_input(Desc, Path) ->
    case file:consult(Path) of
        {ok, [Term]} ->
            Bin = term_to_binary(Term),
            Hex = bin_to_hex(Bin),
            io:format("~s\t~s~n", [Desc, Hex]);
        {ok, Terms} ->
            io:format("~s\terror:expected_single_term_got_~p~n", [Desc, length(Terms)]);
        {error, Reason} ->
            Msg = lists:flatten(io_lib:format("~p", [Reason])),
            io:format("~s\terror:~s~n", [Desc, Msg])
    end.

strip_eol(Line) ->
    string:trim(Line, trailing, "\r\n").

bin_to_hex(Bin) ->
    lists:flatten([io_lib:format("~2.16.0B", [B]) || <<B>> <= Bin]).
