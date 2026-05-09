#!/usr/bin/env escript
%% erl_term_probe.erl -- Erlang side of the rizer-erl-term differential oracle.
%%
%% Reads `<description>\t<source_text>` from stdin, one pair per line.
%% For each line the script:
%%
%%   1. Scans the source text via erl_scan:string/1.
%%   2. Parses via erl_parse:parse_term/1.
%%   3. Encodes via term_to_binary/1.
%%   4. Emits one output line:
%%
%%        <description>\t<hex_of_encoded_bytes>
%%
%% The description is echoed verbatim so the Rust side can pair output lines
%% with their inputs without relying on ordering.
%%
%% On scan or parse error, emits:
%%        <description>\terror:<reason>
%%
%% See ADR 0008 for the oracle discipline.

-mode(compile).

main([]) ->
    each_line().

each_line() ->
    case io:get_line('') of
        eof ->
            ok;
        Line0 ->
            handle_line(strip_eol(Line0)),
            each_line()
    end.

handle_line("") ->
    ok;
handle_line(Line) ->
    case string:split(Line, "\t") of
        [Desc, Source] ->
            Result = encode_term(Source),
            io:format("~s\t~s~n", [Desc, Result]);
        _ ->
            ok
    end.

encode_term(Source) ->
    case erl_scan:string(Source ++ ".") of
        {ok, Tokens, _} ->
            case erl_parse:parse_term(Tokens) of
                {ok, Term} ->
                    Bin = term_to_binary(Term),
                    hex_encode(binary_to_list(Bin));
                {error, {_, _, Reason}} ->
                    lists:flatten(io_lib:format("error:~p", [Reason]))
            end;
        {error, {_, _, Reason}, _} ->
            lists:flatten(io_lib:format("error:~p", [Reason]))
    end.

%% -- helpers ----------------------------------------------------------

strip_eol(Line) ->
    string:trim(Line, trailing, "\r\n").

hex_encode(Bytes) ->
    lists:flatten([io_lib:format("~2.16.0B", [B]) || B <- Bytes]).
