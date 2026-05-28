#!/usr/bin/env escript
%% etf_probe.erl -- Erlang side of the erly-etf differential oracle.
%%
%% Reads Erlang term source from stdin, one term per line. For each
%% line the script:
%%
%%   1. Scans the source text via erl_scan:string/1.
%%   2. Parses via erl_parse:parse_term/1, or as an expression when the
%%      source is not a standalone literal term.
%%   3. Encodes via term_to_binary/1.
%%   4. Emits one output line:
%%
%%        <source_as_given>\t<hex_of_encoded_bytes>
%%
%% The source is echoed verbatim as the first tab-delimited field so
%% the Rust side can pair each output line with its input without
%% relying on ordering.
%%
%% Notes:
%%   - Pid, Port, and Reference literals are not stable across Erlang
%%     processes/nodes and cannot be expressed in source form via
%%     erl_scan/erl_parse. They are excluded from the curated input
%%     set and tested separately via round-trip property tests.
%%   - The probe runs with -mode(compile) for performance with many
%%     input lines.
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
handle_line(Source) ->
    Encoded = encode_term(Source),
    io:format("~s\t~s~n", [Source, Encoded]).

encode_term(Source) ->
    case erl_scan:string(Source ++ ".") of
        {ok, Tokens, _} ->
            case parse_or_eval(Tokens) of
                {ok, Term} ->
                    Bin = term_to_binary(Term),
                    hex_encode(binary_to_list(Bin));
                {error, {_, _, Reason}} ->
                    Msg = lists:flatten(io_lib:format("parse_error:~p", [Reason])),
                    Msg
            end;
        {error, {_, _, Reason}, _} ->
            Msg = lists:flatten(io_lib:format("scan_error:~p", [Reason])),
            Msg
    end.

parse_or_eval(Tokens) ->
    case erl_parse:parse_term(Tokens) of
        {ok, Term} ->
            {ok, Term};
        {error, _} ->
            case erl_parse:parse_exprs(Tokens) of
                {ok, Exprs} ->
                    try
                        {value, Term, _Bindings} = erl_eval:exprs(Exprs, []),
                        {ok, Term}
                    catch
                        Class:Reason ->
                            {error, {0, erl_eval, {Class, Reason}}}
                    end;
                Error ->
                    Error
            end
    end.

%% -- helpers ----------------------------------------------------------

strip_eol(Line) ->
    string:trim(Line, trailing, "\r\n").

hex_encode(Bytes) ->
    lists:flatten([io_lib:format("~2.16.0B", [B]) || B <- Bytes]).
