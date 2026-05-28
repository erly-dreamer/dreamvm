#!/usr/bin/env escript
%% erl_ast_probe.erl -- Erlang side of the erly-erl-ast differential oracle.
%%
%% Reads from stdin a series of blocks. Each block consists of:
%%   - A header line:  <description>
%%   - One or more lines of Erlang module source.
%%   - A sentinel line: ===END===
%%
%% For each block the probe:
%%   1. Writes the source to a temp .erl file.
%%   2. Compiles it via compile:file/2 with [debug_info, binary,
%%      return_errors] to get a BEAM binary in memory.
%%   3. Extracts the abstract_code chunk via beam_lib:chunks/2.
%%      OTP's beam_lib wraps the Dbgi payload in {raw_abstract_v1, Forms}
%%      when you ask for the legacy `abstract_code` name; we unwrap it.
%%   4. Emits one output line per block:
%%
%%        <description>\t<absform_etf_hex>\t<fingerprint>
%%
%%      - description:     echoed from the header so Rust can pair I/O.
%%      - absform_etf_hex: hex of term_to_binary(Forms) for the bare
%%                         form list (without the raw_abstract_v1 wrapper).
%%      - fingerprint:     structural summary:
%%                         "module:M|exports:N|functions:[f/A,...]|forms:[tag,...]"
%%                         Forms list uses short tags so changes are visible.
%%
%% If compilation fails, emits:
%%   <description>\terror:<reason>
%%
%% The probe runs with -mode(compile) for performance.
%% See ADR 0008 for the oracle discipline.

-mode(compile).

main([]) ->
    TmpDir = make_temp_dir(),
    process_blocks(TmpDir, []).

%% Read one block at a time.  A block ends when we see ===END=== or eof.
process_blocks(TmpDir, _Acc) ->
    case read_block() of
        eof ->
            ok;
        {Desc, Lines} ->
            handle_block(TmpDir, Desc, Lines),
            process_blocks(TmpDir, [])
    end.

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
    ErlFile = filename:join(TmpDir, "probe_module.erl"),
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
            %% Normalise the -file attribute path so the ETF hex stays
            %% deterministic across machines (probe.erl now compiles in
            %% a PID-scoped tmp directory; the raw absolute path would
            %% otherwise vary per run).
            Forms = normalise_file_attrs(Forms0),
            EtfHex = hex_encode(binary_to_list(term_to_binary(Forms))),
            FP = fingerprint(Forms),
            io:format("~s\t~s\t~s~n", [Desc, EtfHex, FP]);
        {error, Errors, _Warnings} ->
            Msg = format_errors(Errors),
            io:format("~s\terror:~s~n", [Desc, Msg]);
        error ->
            io:format("~s\terror:compile_failed~n", [Desc])
    end.

%% Replace the absolute path inside any {attribute, _, file, {Path, Line}}
%% form with the bare basename so the ETF hex stays deterministic when
%% the probe runs from a PID-scoped tmp directory.
normalise_file_attrs(Forms) ->
    [normalise_form(F) || F <- Forms].

normalise_form({attribute, Anno, file, {Path, Line}}) ->
    {attribute, Anno, file, {filename:basename(Path), Line}};
normalise_form(F) ->
    F.

%% Build a deterministic structural fingerprint from the form list.
%% Format: "module:M|exports:N|functions:[f/A,...]|forms:[tag,...]"
fingerprint(Forms) ->
    ModName = extract_module_name(Forms),
    Exports = extract_exports(Forms),
    Functions = extract_functions(Forms),
    Tags = [form_tag(F) || F <- Forms],
    ExportStr = integer_to_list(length(Exports)),
    FunStrs = string:join([atom_to_list(N) ++ "/" ++ integer_to_list(A)
                           || {N, A} <- Functions], ","),
    TagStrs = string:join(Tags, ","),
    "module:" ++ ModName ++
    "|exports:" ++ ExportStr ++
    "|functions:[" ++ FunStrs ++ "]" ++
    "|forms:[" ++ TagStrs ++ "]".

extract_module_name([]) -> "unknown";
extract_module_name([{attribute, _Anno, module, M} | _]) ->
    atom_to_list(M);
extract_module_name([_ | Rest]) ->
    extract_module_name(Rest).

extract_exports([]) -> [];
extract_exports([{attribute, _Anno, export, Es} | Rest]) ->
    Es ++ extract_exports(Rest);
extract_exports([_ | Rest]) ->
    extract_exports(Rest).

extract_functions([]) -> [];
extract_functions([{function, _Anno, N, A, _Clauses} | Rest]) ->
    [{N, A} | extract_functions(Rest)];
extract_functions([_ | Rest]) ->
    extract_functions(Rest).

form_tag({attribute, _Anno, module, _}) -> "module";
form_tag({attribute, _Anno, export, _}) -> "export";
form_tag({attribute, _Anno, import, _}) -> "import";
form_tag({attribute, _Anno, import_record, _}) -> "import_record";
form_tag({attribute, _Anno, export_record, _}) -> "export_record";
form_tag({attribute, _Anno, file, _}) -> "file";
form_tag({attribute, _Anno, behaviour, _}) -> "behaviour";
form_tag({attribute, _Anno, behavior, _}) -> "behavior";
form_tag({attribute, _Anno, compile, _}) -> "compile";
form_tag({attribute, _Anno, record, _}) -> "record";
form_tag({attribute, _Anno, native_record, _}) -> "native_record";
form_tag({attribute, _Anno, type, _}) -> "type";
form_tag({attribute, _Anno, opaque, _}) -> "opaque";
form_tag({attribute, _Anno, nominal, _}) -> "nominal";
form_tag({attribute, _Anno, spec, _}) -> "spec";
form_tag({attribute, _Anno, callback, _}) -> "callback";
form_tag({function, _Anno, _N, _A, _}) -> "function";
form_tag({eof, _}) -> "eof";
form_tag({attribute, _Anno, Name, _}) ->
    "attr:" ++ atom_to_list(Name);
form_tag(Other) ->
    io_lib:format("unknown:~p", [Other]).

format_errors([]) -> "compile_error";
format_errors([{_File, ErrList} | _]) ->
    case ErrList of
        [{_Line, Mod, Desc} | _] ->
            lists:flatten(Mod:format_error(Desc));
        _ ->
            "compile_error"
    end.

%% Create a per-process temp directory for this probe run.
%%
%% PID-scoped path so concurrent runs (two devs, parallel CI shards)
%% do not collide on a fixed /tmp directory.
%%
%% Note: this changes the compiled .erl path between runs, which
%% means the `-file` attribute baked into the abstract form (and
%% thus the ETF hex column) is no longer byte-identical across
%% machines. The fingerprint column ignores annotations and remains
%% stable; if the ETF hex column needs to match across regenerations,
%% normalise the file attribute downstream rather than reverting to
%% a fixed path here.
make_temp_dir() ->
    TmpRoot = os:getenv("TMPDIR", "/tmp"),
    Base = filename:join(TmpRoot, "erly-erl-ast-probe-" ++ os:getpid()),
    %% Remove any stale directory from a previous run, then recreate.
    file:del_dir_r(Base),
    ok = file:make_dir(Base),
    Base.

strip_eol(Line) ->
    string:trim(Line, trailing, "\r\n").

hex_encode(Bytes) ->
    lists:flatten([io_lib:format("~2.16.0B", [B]) || B <- Bytes]).
