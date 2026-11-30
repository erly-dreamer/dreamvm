#!/usr/bin/env escript
%% round_trip_probe.erl -- round-trip validation for erly-erl-ast's printer.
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
%%   3. Extracts the abstract_code chunk via beam_lib:chunks/2.
%%      Normalises the -file attribute path to its basename so the
%%      ETF hex is deterministic across machines.
%%   4. Emits one output line per block:
%%
%%        <description>\tok\t<absform_etf_hex>
%%
%%      if OTP accepted the source, or
%%
%%        <description>\terror:<reason>
%%
%%      if compilation failed.
%%
%%      - description:     echoed from the header so Rust can pair I/O.
%%      - absform_etf_hex: hex of term_to_binary(Forms), the bare
%%                         form list after -file normalisation.
%%
%% I/O protocol mirrors ../erl-rewrite/probe.erl (the structural oracle).  Direct-invoke: the Rust test shells out to `escript` rather
%% than going through a gen-* xtask command.
%%
%% The probe runs with -mode(compile) for performance.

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

process_blocks(TmpDir) ->
    case read_block() of
        eof ->
            ok;
        {Desc, Lines} ->
            handle_block(TmpDir, Desc, Lines),
            process_blocks(TmpDir)
    end.

%% Read one block: header line then source lines until ===END===. End of
%% input inside a block is a framing error (nonzero exit), never a block.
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
            throw({framing_error,
                   lists:flatten(io_lib:format("block `~s` has no ===END=== line", [Desc]))});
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
        {ok, _Mod, Beam} ->
            {ok, {_Mod2, Chunks}} = beam_lib:chunks(Beam, [abstract_code]),
            AbsCode = proplists:get_value(abstract_code, Chunks),
            %% beam_lib wraps the Dbgi payload in {raw_abstract_v1, Forms}
            %% for the legacy abstract_code chunk name.  Unwrap it.
            Forms0 = case AbsCode of
                {raw_abstract_v1, Fs} -> Fs;
                Fs -> Fs
            end,
            %% Normalise the -file attribute path so the ETF hex is
            %% deterministic across machines (probe runs in a PID-scoped
            %% tmp directory; the raw absolute path would vary per run).
            Forms = normalise_file_attrs(Forms0),
            EtfHex = hex_encode(binary_to_list(term_to_binary(Forms))),
            io:format("~s\tok\t~s~n", [Desc, EtfHex]);
        {error, Errors, _Warnings} ->
            Msg = format_errors(Errors),
            io:format("~s\terror:~s~n", [Desc, Msg]);
        error ->
            io:format("~s\terror:compile_failed~n", [Desc])
    end.

%% Replace the absolute path inside any {attribute, _, file, {Path, Line}}
%% form with the bare basename so the ETF hex stays deterministic when
%% the probe runs from a PID-scoped tmp directory.
%%
%% Lifted verbatim from probe.erl (the structural oracle) in this directory.
normalise_file_attrs(Forms) ->
    [normalise_form(F) || F <- Forms].

normalise_form({attribute, Anno, file, {Path, Line}}) ->
    {attribute, Anno, file, {filename:basename(Path), Line}};
normalise_form(F) ->
    F.

format_errors([]) -> "compile_error";
format_errors([{_File, ErrList} | _]) ->
    case ErrList of
        [{_Line, Mod, Desc} | _] ->
            lists:flatten(Mod:format_error(Desc));
        _ ->
            "compile_error"
    end.

%% PID-scoped temp directory so concurrent runs do not collide.
%%
%% Lifted verbatim from probe.erl in this directory.
make_temp_dir() ->
    TmpRoot = os:getenv("TMPDIR", "/tmp"),
    Base = filename:join(TmpRoot, "erly-erl-ast-roundtrip-" ++ os:getpid()),
    file:del_dir_r(Base),
    ok = file:make_dir(Base),
    Base.

strip_eol(Line) ->
    string:trim(Line, trailing, "\r\n").

%% Hex-encode a list of bytes.
%%
%% Lifted verbatim from probe.erl in this directory.
hex_encode(Bytes) ->
    lists:flatten([io_lib:format("~2.16.0B", [B]) || B <- Bytes]).
