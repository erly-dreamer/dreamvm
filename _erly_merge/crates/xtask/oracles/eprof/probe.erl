#!/usr/bin/env escript
%% eprof/probe.erl -- canonical-implementation probe for the
%% rizer-eprof differential oracle.
%%
%% Reads one path to an `.oracle.term` file per line on stdin. Each
%% `.oracle.term` file was written by the fixture generator and contains
%% a structured Erlang term:
%%
%%   {Mode, Processes}
%%
%% where:
%%   Mode      = procs | total
%%   Processes = [{PidString, TotalCalls, TotalUs, TopMfas}]
%%   TopMfas   = [{MfaString, Calls, Us}]  -- top 20 lex-sorted by MFA
%%
%% Emits one TSV line per input:
%%
%%   <fixture_name>\tanalysis\t<mode>\t<per_process_block>
%%
%% where per_process_block is:
%%   pid1|calls1|us1|mfa1=c1:t1,...;pid2|calls2|us2|...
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
handle(OracleTermPath) ->
    FixtureName = filename:basename(filename:dirname(OracleTermPath)),
    try
        emit_oracle(OracleTermPath, FixtureName)
    catch
        Class:Reason:_Stack ->
            io:format("~s\terror:~999999p:~999999p~n",
                      [FixtureName, Class, Reason])
    end.

emit_oracle(OracleTermPath, FixtureName) ->
    {ok, Bin} = file:read_file(OracleTermPath),
    {ok, Term, _} = erl_scan:string(binary_to_list(Bin) ++ "."),
    {ok, OracleTerm} = erl_parse:parse_term(Term),
    {Mode, Processes} = OracleTerm,
    ModeStr = atom_to_list(Mode),
    ProcStr = encode_processes(Processes),
    io:format("~s\tanalysis\t~s\t~s~n",
              [FixtureName, ModeStr, ProcStr]).

encode_processes([]) ->
    "";
encode_processes(Processes) ->
    Parts = [encode_process(P) || P <- Processes],
    string:join(Parts, ";").

encode_process({PidStr, TotalCalls, TotalUs, TopMfas}) ->
    MfaStr = encode_mfas(TopMfas),
    io_lib:format("~s|~b|~b|~s",
                  [PidStr, TotalCalls, TotalUs, MfaStr]).

encode_mfas([]) ->
    "";
encode_mfas(TopMfas) ->
    Parts = [io_lib:format("~s=~b:~b", [MfaStr, Calls, Us])
             || {MfaStr, Calls, Us} <- TopMfas],
    string:join([lists:flatten(P) || P <- Parts], ",").
