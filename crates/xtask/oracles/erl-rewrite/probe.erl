#!/usr/bin/env escript
%% erl_rewrite_probe.erl -- Erlang side of the erly-erl-rewrite differential test.
%%
%% Reads blocks from stdin. Each block:
%%
%%   <description>
%%   <entry_function>:<arity>
%%   <args_erlang_term>.
%%   ---SOURCE---
%%   <erlang source...>
%%   ===END===
%%
%% For each block the probe:
%%   1. Writes the source to a temp .erl file.
%%   2. Compiles via compile:file/2 with [debug_info, binary, return_errors].
%%   3. Loads the binary via code:load_binary/3.
%%   4. Applies the entry function with the parsed args.
%%   5. Emits one output line:
%%
%%        <description>\tok:<result term, printed with ~w on one line>
%%
%%      or
%%
%%        <description>\terror:<reason>
%%        <description>\tload_error:<reason>   (the module failed to load)
%%
%% The probe runs with -mode(compile) for performance.
%% Used by erly-erl-rewrite's realfixture tests.

-mode(compile).

main([]) ->
    TmpDir = make_temp_dir(),
    Result =
        try
            process_blocks(TmpDir)
        catch
            throw:{framing_error, Reason} -> {error, Reason}
        after
            file:del_dir_r(TmpDir)
        end,
    case Result of
        ok ->
            ok;
        {error, Msg} ->
            io:format(standard_error, "probe framing error: ~s~n", [Msg]),
            halt(1)
    end.

%% A malformed stream must never read as a clean run: main/1 reports it on
%% stderr and exits nonzero after cleaning up.
framing_error(Reason) ->
    throw({framing_error, lists:flatten(Reason)}).

process_blocks(TmpDir) ->
    case read_block() of
        eof ->
            ok;
        {Desc, FunSpec, ArgsStr, Lines} ->
            handle_block(TmpDir, Desc, FunSpec, ArgsStr, Lines),
            process_blocks(TmpDir)
    end.

%% Block format:
%%   Line 1: description
%%   Line 2: function:arity
%%   Line 3: args term (ends with .)
%%   Line 4: ---SOURCE---
%%   Lines until ===END===: Erlang source
read_block() ->
    case io:get_line('') of
        eof ->
            eof;
        Line0 ->
            Desc = strip_eol(Line0),
            FunSpec = strip_eol(header_line("function:arity", Desc)),
            ArgsStr = strip_eol(header_line("args term", Desc)),
            case strip_eol(header_line("source marker", Desc)) of
                "---SOURCE---" -> ok;
                Other -> framing_error(io_lib:format(
                           "block `~s`: expected ---SOURCE---, got ~p", [Desc, Other]))
            end,
            {Desc, FunSpec, ArgsStr, read_source_lines(Desc, [])}
    end.

header_line(What, Desc) ->
    case io:get_line('') of
        eof -> framing_error(io_lib:format("block `~s` ends before its ~s line", [Desc, What]));
        Line -> Line
    end.

read_source_lines(Desc, Acc) ->
    case io:get_line('') of
        eof ->
            framing_error(io_lib:format("block `~s` has no ===END=== line", [Desc]));
        Line0 ->
            case strip_eol(Line0) of
                "===END===" ->
                    lists:reverse(Acc);
                Stripped ->
                    read_source_lines(Desc, [Stripped | Acc])
            end
    end.

handle_block(TmpDir, Desc, FunSpec, ArgsStr, Lines) ->
    %% Parse function:arity
    case parse_fun_spec(FunSpec) of
        {ok, FunName, Arity} ->
            %% Parse args term
            case parse_args(ArgsStr, Arity) of
                {ok, Args} ->
                    Source = string:join(Lines, "\n"),
                    ErlFile = filename:join(TmpDir, "probe_module.erl"),
                    ok = file:write_file(ErlFile, Source),
                    case compile:file(ErlFile, [debug_info, binary, return_errors,
                                                no_error_module_mismatch]) of
                        {ok, ModName, Beam} ->
                            %% Unload any previous version to avoid stale module issues.
                            code:purge(ModName),
                            case code:load_binary(ModName, "probe", Beam) of
                                {module, ModName} ->
                                    try
                                        Result = apply(ModName, FunName, Args),
                                        %% ~w renders any term on ONE line, so
                                        %% a consumer that reads one line per
                                        %% block always sees the whole value
                                        %% (~p would wrap long lists and let
                                        %% two different values share a first
                                        %% line).
                                        io:format("~s\tok:~w~n", [Desc, Result])
                                    catch
                                        Class:Reason ->
                                            io:format("~s\terror:~p:~p~n", [Desc, Class, Reason])
                                    end;
                                {error, LoadReason} ->
                                    io:format("~s\tload_error:~p~n", [Desc, LoadReason])
                            end;
                        {error, Errors, _Warnings} ->
                            Msg = format_errors(Errors),
                            io:format("~s\terror:compile:~s~n", [Desc, Msg]);
                        error ->
                            io:format("~s\terror:compile_failed~n", [Desc])
                    end;
                {error, Reason} ->
                    io:format("~s\terror:parse_args:~s~n", [Desc, Reason])
            end;
        {error, Reason} ->
            io:format("~s\terror:parse_funspec:~s~n", [Desc, Reason])
    end.

parse_fun_spec(Spec) ->
    case string:split(Spec, ":") of
        [FunStr, ArityStr] ->
            case string:to_integer(ArityStr) of
                {Arity, ""} ->
                    {ok, list_to_atom(FunStr), Arity};
                _ ->
                    {error, "bad arity in funspec"}
            end;
        _ ->
            {error, "bad funspec format (expected fun:arity)"}
    end.

parse_args(ArgsStr, Arity) ->
    %% ArgsStr is an Erlang term that evaluates to a list of args.
    %% For arity-0 functions, ArgsStr should be "[]".
    %% Ensure it ends with '.'.
    case ArgsStr of
        "" -> {error, "empty args term"};
        _ -> parse_args_term(ArgsStr, Arity)
    end.

parse_args_term(ArgsStr, Arity) ->
    Terminated = case lists:last(ArgsStr) of
        $. -> ArgsStr;
        _  -> ArgsStr ++ "."
    end,
    case erl_scan:string(Terminated) of
        {ok, Tokens, _} ->
            case erl_parse:parse_term(Tokens) of
                {ok, Term} when is_list(Term), length(Term) =:= Arity ->
                    {ok, Term};
                {ok, _} ->
                    {error, "args list length does not match arity"};
                {error, Reason} ->
                    {error, lists:flatten(io_lib:format("parse: ~p", [Reason]))}
            end;
        {error, Reason, _} ->
            {error, lists:flatten(io_lib:format("scan: ~p", [Reason]))}
    end.

format_errors([]) -> "compile_error";
format_errors([{_File, ErrList} | _]) ->
    case ErrList of
        [{_Line, Mod, Desc} | _] ->
            lists:flatten(Mod:format_error(Desc));
        _ ->
            "compile_error"
    end.

make_temp_dir() ->
    TmpRoot = os:getenv("TMPDIR", "/tmp"),
    Base = filename:join(TmpRoot, "erly-erl-rewrite-probe-" ++ os:getpid()),
    file:del_dir_r(Base),
    ok = file:make_dir(Base),
    Base.

strip_eol(Line) ->
    string:trim(Line, trailing, "\r\n").
