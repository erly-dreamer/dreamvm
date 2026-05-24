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
    %% Set stdout to unicode so that ~ts emits raw UTF-8 for MFA strings
    %% containing non-latin1 codepoints (e.g. the unicode_module scenario
    %% where the module atom's name is a Cyrillic word stored in oracle.term
    %% as a list of Unicode code points). Without this, ~ts on a latin1 fd
    %% renders codepoints > 127 as \x{HEX} escape sequences, which would
    %% not match rizer's mfa.to_string() output (raw UTF-8 in single quotes).
    io:setopts([{encoding, unicode}]),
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
    %% ~ts (not ~s) for ProcStr: MFA strings may contain Unicode codepoints
    %% above 127 when the module atom name is non-latin1 (the unicode_module
    %% scenario). ~ts writes the list as UTF-8 so the Rust oracle reader
    %% receives a valid UTF-8 string to match against mfa.to_string().
    io:format("~s\tanalysis\t~s\t~ts~n",
              [FixtureName, ModeStr, ProcStr]).

encode_processes([]) ->
    "";
encode_processes(Processes) ->
    Parts = [encode_process(P) || P <- Processes],
    string:join(Parts, ";").

encode_process({PidStr, TotalCalls, TotalUs, TopMfas}) ->
    MfaStr = encode_mfas(TopMfas),
    %% ~ts for the MFA block: individual MFA strings may contain Unicode.
    io_lib:format("~s|~b|~b|~ts",
                  [PidStr, TotalCalls, TotalUs, MfaStr]).

encode_mfas([]) ->
    "";
encode_mfas(TopMfas) ->
    %% ~ts (not ~s): MFA strings for Unicode module atoms are stored in
    %% oracle.term as lists of Unicode codepoints (> 127). ~ts treats them
    %% as Unicode character lists and emits UTF-8 bytes; ~s would crash on
    %% codepoints > 255.
    Parts = [io_lib:format("~ts=~b:~b", [MfaStr, Calls, Us])
             || {MfaStr, Calls, Us} <- TopMfas],
    string:join([lists:flatten(P) || P <- Parts], ",").
