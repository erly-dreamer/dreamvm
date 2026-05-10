#!/usr/bin/env escript
%% cprof/probe.erl -- canonical-implementation probe for the
%% rizer-cprof differential oracle.
%%
%% Reads one path to a `cprof.etf` file per line on stdin. Each
%% `cprof.etf` file was written by the fixture generator as
%% `term_to_binary(cprof:analyse(0))` bytes.
%%
%% The probe decodes each file via OTP's `binary_to_term/1` (the
%% canonical implementation), reduces the result to a comparison shape,
%% and emits one TSV line per input:
%%
%%   <fixture_name>\tanalysis\t<total_call_count>\t<per_module_block>
%%
%% where per_module_block is:
%%   mod1|count1|mfa1=c1,...;mod2|count2|...
%%
%% top_funcs: top 20 functions by call count per module, then lex-sorted
%% by MFA string for stable ordering.
%%
%% On error:
%%   <fixture_name>\terror:<class>:<reason>

-mode(compile).

main([]) ->
    logger:set_primary_config(level, error),
    logger:set_handler_config(default, level, error),
    each_line().

each_line() ->
    case io:get_line('') of
        eof -> ok;
        Line ->
            handle(string:trim(Line, trailing, "\r\n")),
            each_line()
    end.

handle("") -> ok;
handle(EtfPath) ->
    FixtureName = filename:basename(filename:dirname(EtfPath)),
    try
        emit_oracle(EtfPath, FixtureName)
    catch
        Class:Reason:_Stack ->
            io:format("~s\terror:~999999p:~999999p~n",
                      [FixtureName, Class, Reason])
    end.

emit_oracle(EtfPath, FixtureName) ->
    {ok, Bin} = file:read_file(EtfPath),
    %% The fixture generator wrote term_to_binary(cprof:analyse(0)),
    %% so we decode directly via binary_to_term/1.
    Term = binary_to_term(Bin),
    {TotalCallCount, Modules} = decode_analyse_term(Term),
    ModStr = encode_modules(Modules),
    io:format("~s\tanalysis\t~b\t~s~n",
              [FixtureName, TotalCallCount, ModStr]).

%% Decode the cprof:analyse term.
%% analyse/0,1 returns: {AllCallCount, [{Mod, ModCallCount, FuncList}]}
%% analyse/2 returns:   {Mod, ModCallCount, FuncList}
%% We normalise the 3-tuple form to {ModCallCount, [{Mod, ModCallCount, FuncList}]}.
decode_analyse_term({AllCallCount, ModList}) when is_integer(AllCallCount), is_list(ModList) ->
    {AllCallCount, ModList};
decode_analyse_term({Mod, ModCallCount, FuncList})
        when is_atom(Mod), is_integer(ModCallCount), is_list(FuncList) ->
    {ModCallCount, [{Mod, ModCallCount, FuncList}]}.

encode_modules([]) ->
    "";
encode_modules(Modules) ->
    Parts = [encode_module(M) || M <- Modules],
    string:join(Parts, ";").

encode_module({Mod, ModCallCount, FuncList}) ->
    TopFuncs = top_funcs(FuncList, 20),
    FuncStr = encode_funcs(TopFuncs),
    io_lib:format("~s|~b|~s",
                  [atom_to_list(Mod), ModCallCount, FuncStr]).

encode_funcs([]) ->
    "";
encode_funcs(Funcs) ->
    Parts = [io_lib:format("~s=~b", [MfaStr, Count])
             || {MfaStr, Count} <- Funcs],
    string:join([lists:flatten(P) || P <- Parts], ",").

top_funcs(FuncList, N) ->
    %% FuncList: [{{Mod, Fun, Arity}, Count}]
    Pairs = [{mfa_to_string(MFA), Count} || {MFA, Count} <- FuncList],
    %% Sort by descending count, then lex MFA for tiebreak; take top N;
    %% re-sort lex by MFA string for stable oracle output.
    Sorted = lists:sort(fun({K1, V1}, {K2, V2}) ->
        if V1 > V2 -> true;
           V1 < V2 -> false;
           true -> K1 =< K2
        end
    end, Pairs),
    Top = lists:sublist(Sorted, N),
    lists:sort(fun({K1, _}, {K2, _}) -> K1 =< K2 end, Top).

mfa_to_string({M, F, A}) ->
    lists:flatten(io_lib:format("~w:~tw/~w", [M, F, A])).
