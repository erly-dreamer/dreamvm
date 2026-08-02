#!/usr/bin/env escript
%% io_lib_probe.erl -- Erlang side of the erly-io-lib differential oracle.
%%
%% Reads `<description>\t<kind>\t<format>\t<args_source>` from stdin, one
%% tuple per line (tab-separated). For each line:
%%
%%   - kind = "format": evaluate <args_source> (an Erlang expression yielding
%%     the list of args), run io_lib:format(<format>, Args), capture the
%%     rendered text.
%%   - kind = "format_chardata": run the same formatter but capture the
%%     flattened chardata as ETF. This preserves integers that are not Unicode
%%     scalars, which the text/UTF-8 capture cannot represent.
%%   - kind = "write":  evaluate <args_source> to a single term, run
%%     io_lib:write(Term) (<format> is ignored, conventionally "-").
%%
%% Emits one output line:
%%
%%     <description>\t<output_hex>\t<args_etf_hex>
%%
%% where:
%%   - <output_hex>   = hex of the UTF-8 bytes for format/write, or hex of
%%                      term_to_binary(flattened chardata) for
%%                      format_chardata. The Rust side compares the matching
%%                      representation byte-for-byte.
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
run_case("format_chardata", Format, ArgsSource) ->
    case parse_term(ArgsSource) of
        {ok, Args} when is_list(Args) ->
            try
                Rendered = lists:flatten(io_lib:format(Format, Args)),
                RenderedBin = term_to_binary(Rendered),
                ArgsBin = term_to_binary(Args),
                io_lib:format("~s\t~s", [hex(RenderedBin), hex(ArgsBin)])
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

%% Evaluate <args_source> as an Erlang *expression*, not merely a term
%% literal. Every term literal is also an expression that evaluates to
%% itself, so the curated term-source cases are unaffected; evaluation is
%% what lets a case name a value with no source literal at all. Ports are
%% the motivating instance: `#Port<0.3>` is not parseable Erlang, so a port
%% case reaches its term through `binary_to_term(<<...V4_PORT_EXT...>>)`,
%% which keeps the id deterministic across regenerations (an
%% `open_port/2` would renumber).
parse_term(Source) ->
    case erl_scan:string(Source ++ ".") of
        {ok, Tokens, _} ->
            case erl_parse:parse_exprs(Tokens) of
                {ok, Exprs} ->
                    try erl_eval:exprs(Exprs, erl_eval:new_bindings()) of
                        {value, Term, _} -> {ok, Term}
                    catch
                        Class:Reason -> {error, {Class, Reason}}
                    end;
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
