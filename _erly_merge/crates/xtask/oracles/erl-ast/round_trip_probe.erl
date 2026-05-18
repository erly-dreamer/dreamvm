#!/usr/bin/env escript
%% round_trip_probe.erl -- round-trip validation for rizer-erl-ast's printer.
%%
%% Reads from stdin a series of blocks.  Each block consists of:
%%   - A header line:  <description>
%%   - One or more lines of Erlang module source (the printer's output).
%%   - A sentinel line: ===END===
%%
%% For each block the probe:
%%   1. Writes the source to a temp .erl file.
%%   2. Compiles it via compile:file/2 with [debug_info, binary,
%%      return_errors, no_error_module_mismatch] to get a BEAM binary.
%%   3. Emits one output line per block:
%%
%%        <description>\tok
%%
%%      if OTP accepted the source, or
%%
%%        <description>\terror:<reason>
%%
%%      if compilation failed.
%%
%% This probe only asserts that the printer output is syntactically
%% valid Erlang that OTP accepts.  Structural equivalence (anno-erased
%% AST with literal canonicalisation, per the contract in print.rs) is
%% a stronger property -- it would require extracting abstract_code from
%% the freshly-compiled BEAM and comparing forms under the equivalence
%% relation defined in docs/crates/rizer-erl-ast.md.  That is a natural
%% follow-up; the scaffolding from probe.erl in this directory (which
%% already extracts and fingerprints abstract_code) is the right base.
%%
%% I/O protocol mirrors probe.erl in this directory (the structural
%% oracle).  Direct-invoke: the Rust test shells out to `escript` rather
%% than going through a gen-* xtask command.
%%
%% The probe runs with -mode(compile) for performance.

-mode(compile).

main([]) ->
    TmpDir = make_temp_dir(),
    process_blocks(TmpDir).

process_blocks(TmpDir) ->
    case read_block() of
        eof ->
            ok;
        {Desc, Lines} ->
            handle_block(TmpDir, Desc, Lines),
            process_blocks(TmpDir)
    end.

%% Read one block: header line then source lines until ===END=== or eof.
read_block() ->
    case io:get_line('') of
        eof ->
            eof;
        Line0 ->
            Desc = strip_eol(Line0),
            read_source_lines(Desc, [])
    end.

read_source_lines(Desc, Acc) ->
    case io:get_line('') of
        eof ->
            {Desc, lists:reverse(Acc)};
        Line0 ->
            Stripped = strip_eol(Line0),
            case Stripped of
                "===END===" ->
                    {Desc, lists:reverse(Acc)};
                _ ->
                    read_source_lines(Desc, [Stripped | Acc])
            end
    end.

handle_block(TmpDir, Desc, Lines) ->
    Source = string:join(Lines, "\n"),
    ErlFile = filename:join(TmpDir, "round_trip_module.erl"),
    ok = file:write_file(ErlFile, Source),
    Result = compile:file(ErlFile, [debug_info, binary, return_errors,
                                     no_error_module_mismatch]),
    case Result of
        {ok, _Mod, _Beam} ->
            io:format("~s\tok~n", [Desc]);
        {error, Errors, _Warnings} ->
            Msg = format_errors(Errors),
            io:format("~s\terror:~s~n", [Desc, Msg]);
        error ->
            io:format("~s\terror:compile_failed~n", [Desc])
    end.

format_errors([]) -> "compile_error";
format_errors([{_File, ErrList} | _]) ->
    case ErrList of
        [{_Line, Mod, Desc} | _] ->
            lists:flatten(Mod:format_error(Desc));
        _ ->
            "compile_error"
    end.

%% PID-scoped temp directory so concurrent runs do not collide.
make_temp_dir() ->
    TmpRoot = os:getenv("TMPDIR", "/tmp"),
    Base = filename:join(TmpRoot, "rizer-erl-ast-roundtrip-" ++ os:getpid()),
    file:del_dir_r(Base),
    ok = file:make_dir(Base),
    Base.

strip_eol(Line) ->
    string:trim(Line, trailing, "\r\n").
