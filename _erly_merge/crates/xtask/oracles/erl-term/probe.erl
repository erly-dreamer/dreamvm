#!/usr/bin/env escript
%% erl_term_probe.erl -- Erlang side of the erly-erl-term differential oracle.
%%
%% Reads `<description>\t<source_text>` from stdin, one pair per line.
%% For each line the script:
%%
%%   1. Scans the source text via erl_scan:string/2, anchored at {1,1} so
%%      error locations carry a column and not just a line.
%%   2. Parses via erl_parse:parse_term/1.
%%   3. Emits one output line, in one of three shapes:
%%
%%        <description>\tok:<hex_of_term_to_binary>
%%        <description>\tparse_error:<line>:<col>:<reason>
%%        <description>\tscan_error:<line>:<col>:<reason>
%%
%% The description is echoed verbatim so the Rust side can pair output lines
%% with their inputs without relying on ordering.
%%
%% A rejection is a *result*, not a harness failure: the corpus deliberately
%% carries inputs OTP refuses, so that erly can be held to refusing them too.
%% Which of the two an input is meant to be is declared on the Rust side --
%% `inputs.toml` has separate `[[input]]` and `[[reject]]` arrays -- and the
%% generator cross-checks the declaration against what this probe reports.
%%
%% `<reason>` is the human-readable text from the reporting module's
%% `format_error/1`, not the raw reason term: the raw term is an internal
%% shape (`{illegal, integer}`, a partially-built token list) that reads as
%% noise in a committed fixture, while `format_error/1` output is the same
%% string the Erlang shell would print.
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
            io:format("~s\t~ts~n", [Desc, Result]);
        _ ->
            ok
    end.

encode_term(Source) ->
    case erl_scan:string(Source ++ ".", {1, 1}) of
        {ok, Tokens, _} ->
            case erl_parse:parse_term(Tokens) of
                {ok, Term} ->
                    Bin = term_to_binary(Term),
                    "ok:" ++ hex_encode(binary_to_list(Bin));
                {error, ErrorInfo} ->
                    format_failure("parse_error", ErrorInfo)
            end;
        {error, ErrorInfo, _} ->
            format_failure("scan_error", ErrorInfo)
    end.

%% ErrorInfo is `{Location, Module, Reason}`; Location is `{Line, Col}`
%% because the scan was anchored at {1,1}.
format_failure(Kind, {{Line, Col}, Module, Reason}) ->
    Text = normalise(Module:format_error(Reason)),
    lists:flatten(io_lib:format("~s:~w:~w:~ts", [Kind, Line, Col, Text])).

%% -- helpers ----------------------------------------------------------

%% `format_error/1` returns a deep io_list and may embed a newline for a
%% long diagnostic; the probe protocol is one line per input, so flatten
%% and fold whitespace back into spaces.
normalise(IoList) ->
    Flat = unicode:characters_to_list(IoList),
    Folded = lists:map(
        fun
            ($\n) -> $\s;
            ($\r) -> $\s;
            ($\t) -> $\s;
            (C) -> C
        end,
        Flat
    ),
    string:trim(Folded).

strip_eol(Line) ->
    string:trim(Line, trailing, "\r\n").

hex_encode(Bytes) ->
    lists:flatten([io_lib:format("~2.16.0B", [B]) || B <- Bytes]).
