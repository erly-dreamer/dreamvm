#!/usr/bin/env escript
%% etf_term_order_probe.erl -- Erlang side of the erly-etf term-order
%% differential oracle.
%%
%% Reads one PAIR of Erlang term sources per stdin line, tab-separated:
%%
%%     <left_source>\t<right_source>
%%
%% For each line the script:
%%
%%   1. Scans + parses each source via erl_scan/erl_parse (falling back
%%      to erl_eval for expression sources), identically to the sibling
%%      encode oracle probe (`oracles/etf/probe.erl`).
%%   2. Computes the standard term order of the two terms using the term
%%      comparison operators `<` / `>` (the same order `lists:sort/1` and
%%      `ordered_set` tables use).
%%   3. Emits one output line:
%%
%%        <left_source>\t<right_source>\t<lt|eq|gt>
%%
%% The two sources are echoed verbatim as the first two tab-delimited
%% fields so the Rust side can pair each output line with its input
%% without relying on ordering.
%%
%% `eq` means the two terms compare equal in *standard* order (neither
%% `<` nor `>`). This is NOT `=:=`: an integer and a float of equal
%% value (`1` and `1.0`) are `eq` here because standard order treats
%% them as occupying the same position, even though `1 =:= 1.0` is
%% false. This matches `erly_etf::compare_terms` returning
%% `Ordering::Equal` for them.
%%
%% Notes:
%%   - Pid, Port, Reference, fun, and native-record literals are not
%%     expressible as stable Erlang source, so they are absent from the
%%     curated input set (mirroring the encode oracle). Their ordering
%%     is covered by in-crate unit tests only.
%%   - The probe runs with -mode(compile) for performance.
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
    {LeftSrc, RightSrc} = split_pair(Line),
    Result = compare_sources(LeftSrc, RightSrc),
    io:format("~s\t~s\t~s~n", [LeftSrc, RightSrc, Result]).

%% Split on the FIRST tab; curated sources never contain a literal tab.
split_pair(Line) ->
    case string:split(Line, "\t", leading) of
        [L, R] -> {L, R};
        [L] -> {L, ""}
    end.

compare_sources(LeftSrc, RightSrc) ->
    case {parse_term(LeftSrc), parse_term(RightSrc)} of
        {{ok, L}, {ok, R}} ->
            if
                L < R -> "lt";
                L > R -> "gt";
                true -> "eq"
            end;
        {{error, Reason}, _} ->
            lists:flatten(io_lib:format("error:left:~p", [Reason]));
        {_, {error, Reason}} ->
            lists:flatten(io_lib:format("error:right:~p", [Reason]))
    end.

parse_term(Source) ->
    case erl_scan:string(Source ++ ".") of
        {ok, Tokens, _} ->
            parse_or_eval(Tokens);
        {error, {_, _, Reason}, _} ->
            {error, {scan, Reason}}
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
                            {error, {eval, Class, Reason}}
                    end;
                {error, {_, _, Reason}} ->
                    {error, {parse, Reason}}
            end
    end.

%% -- helpers ----------------------------------------------------------

strip_eol(Line) ->
    string:trim(Line, trailing, "\r\n").
