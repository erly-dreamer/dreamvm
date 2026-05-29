#!/usr/bin/env escript
%% io_lib_probe.erl -- Erlang side of the erly-io-lib differential oracle.
%%
%% Reads `<description>\t<kind>\t<format>\t<args_source>` from stdin, one
%% tuple per line (tab-separated). For each line:
%%
%%   - kind = "format": parse <args_source> (an Erlang term-source list of
%%     args), run io_lib:format(<format>, Args), capture the rendered text.
%%   - kind = "write":  parse <args_source> as a single term, run
%%     io_lib:write(Term) (<format> is ignored, conventionally "-").
%%
%% Emits one output line:
%%
%%     <description>\t<output_hex>\t<args_etf_hex>
%%
%% where:
%%   - <output_hex>   = hex of the UTF-8 bytes of the rendered output. The
%%                      Rust side compares its own render to this byte-for-byte.
%%   - <args_etf_hex> = hex of term_to_binary(Args) so the Rust side can
%%                      decode the exact same Term values (erly-io-lib depends
%%                      only on erly-etf, so it cannot parse Erlang source).
%%
%% The description is echoed verbatim so the Rust side can pair output lines
%% with their inputs without relying on ordering. On error, emits:
%%
%%     <description>\terror:<reason>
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
    case string:split(Line, "\t", all) of
        [Desc, Kind, Format, ArgsSource] ->
            io:format("~s\t~s~n", [Desc, run_case(Kind, Format, ArgsSource)]);
        _ ->
            ok
    end.

run_case("format", Format, ArgsSource) ->
    case parse_term(ArgsSource) of
        {ok, Args} when is_list(Args) ->
            try
                Rendered = lists:flatten(io_lib:format(Format, Args)),
                Bin = unicode:characters_to_binary(Rendered),
                ArgsBin = term_to_binary(Args),
                io_lib:format("~s\t~s", [hex(Bin), hex(ArgsBin)])
            catch
                Class:Reason ->
                    lists:flatten(io_lib:format("error:~p:~p", [Class, Reason]))
            end;
        {ok, _} ->
            "error:args_not_a_list";
        {error, Reason} ->
            lists:flatten(io_lib:format("error:parse:~p", [Reason]))
    end;
run_case("write", _Format, ArgsSource) ->
    case parse_term(ArgsSource) of
        {ok, Term} ->
            try
                Rendered = lists:flatten(io_lib:write(Term)),
                Bin = unicode:characters_to_binary(Rendered),
                TermBin = term_to_binary(Term),
                io_lib:format("~s\t~s", [hex(Bin), hex(TermBin)])
            catch
                Class:Reason ->
                    lists:flatten(io_lib:format("error:~p:~p", [Class, Reason]))
            end;
        {error, Reason} ->
            lists:flatten(io_lib:format("error:parse:~p", [Reason]))
    end;
run_case(Kind, _, _) ->
    lists:flatten(io_lib:format("error:unknown_kind:~p", [Kind])).

parse_term(Source) ->
    case erl_scan:string(Source ++ ".") of
        {ok, Tokens, _} ->
            case erl_parse:parse_term(Tokens) of
                {ok, Term} -> {ok, Term};
                {error, {_, _, Reason}} -> {error, Reason}
            end;
        {error, {_, _, Reason}, _} ->
            {error, Reason}
    end.

%% -- helpers ----------------------------------------------------------

strip_eol(Line) ->
    string:trim(Line, trailing, "\r\n").

hex(Bin) when is_binary(Bin) ->
    lists:flatten([io_lib:format("~2.16.0B", [B]) || B <- binary_to_list(Bin)]).
