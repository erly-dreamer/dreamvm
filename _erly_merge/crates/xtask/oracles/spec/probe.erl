#!/usr/bin/env escript
%% spec_probe.erl -- Erlang side of the rizer-spec structural oracle.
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
%%   3. Extracts the abstract_code chunk via beam_lib:chunks/2 and
%%      unwraps the {raw_abstract_v1, Forms} envelope.
%%   4. Emits one output line per block:
%%
%%        <description>\t<absform_etf_hex>\t<fingerprint>
%%
%%      - description:     echoed from the header so Rust can pair I/O.
%%      - absform_etf_hex: hex of term_to_binary(Forms) for the bare
%%                         form list (without the raw_abstract_v1 wrapper).
%%      - fingerprint:     structural summary of the spec/type/callback
%%                         content (see fingerprint/1 below).
%%
%% If compilation fails, emits:
%%   <description>\terror:<reason>
%%
%% See ADR 0008 for the oracle discipline.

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
            Forms0 = case AbsCode of
                {raw_abstract_v1, Fs} -> Fs;
                Fs -> Fs
            end,
            %% Normalise the -file attribute path so the ETF hex stays
            %% deterministic across machines (the probe now compiles in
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

%% Build a deterministic structural fingerprint focused on the
%% spec/type/callback view of the module.
%%
%% Format:
%%   "specs:[name/A,...]|types:[kind:name/A,...]
%%    |callbacks:[name/A,...]|exported:[name/A,...]
%%    |optional:[name/A,...]"
%%
%% Specs and callbacks are sorted lexicographically by name then arity.
%% Types include their kind prefix (type / opaque / nominal). Exported
%% types and optional callbacks come from -export_type and
%% -optional_callbacks attributes respectively.
fingerprint(Forms) ->
    Home = home_module(Forms),
    Specs    = [fmt_fa(N, A) || {attribute, _, spec, {{N, A}, _}} <- Forms],
    %% Remote -spec M:N/A: emit the M:N/A form unless M is the home
    %% module (in which case the remote shape is semantically a local
    %% spec; rizer-spec collapses both to the same FunctionRef and we
    %% match that view here).
    RemoteSpecs = [case M =:= Home of
                       true  -> fmt_fa(N, A);
                       false -> fmt_mfa(M, N, A)
                   end
                   || {attribute, _, spec, {{M, N, A}, _}} <- Forms],
    AllSpecs = lists:sort(Specs ++ RemoteSpecs),
    Types    = lists:sort([fmt_type(type, N, Params)
                           || {attribute, _, type, {N, _Body, Params}} <- Forms]),
    Opaques  = lists:sort([fmt_type(opaque, N, Params)
                           || {attribute, _, opaque, {N, _Body, Params}} <- Forms]),
    Nominals = lists:sort([fmt_type(nominal, N, Params)
                           || {attribute, _, nominal, {N, _Body, Params}} <- Forms]),
    Callbacks = lists:sort([fmt_fa(N, A) || {attribute, _, callback, {{N, A}, _}} <- Forms]),
    %% Each -export_type / -optional_callbacks attribute is a list of
    %% {Name, Arity}; a module may carry several. Concat across attrs
    %% with lists:append/1 (NOT lists:flatten -- the elements of each
    %% inner list are themselves strings, i.e. char lists).
    Exported = lists:sort(lists:append(
                 [[fmt_fa(N, A) || {N, A} <- L]
                  || {attribute, _, export_type, L} <- Forms])),
    Optional = lists:sort(lists:append(
                 [[fmt_fa(N, A) || {N, A} <- L]
                  || {attribute, _, optional_callbacks, L} <- Forms])),
    AllTypes = lists:sort(Types ++ Opaques ++ Nominals),
    "specs:[" ++ string:join(AllSpecs, ",") ++ "]" ++
    "|types:[" ++ string:join(AllTypes, ",") ++ "]" ++
    "|callbacks:[" ++ string:join(Callbacks, ",") ++ "]" ++
    "|exported:[" ++ string:join(Exported, ",") ++ "]" ++
    "|optional:[" ++ string:join(Optional, ",") ++ "]".

home_module([]) -> undefined;
home_module([{attribute, _, module, M} | _]) -> M;
home_module([_ | T]) -> home_module(T).

fmt_fa(N, A) ->
    atom_to_list(N) ++ "/" ++ integer_to_list(A).

fmt_mfa(M, N, A) ->
    atom_to_list(M) ++ ":" ++ atom_to_list(N) ++ "/" ++ integer_to_list(A).

fmt_type(Kind, N, Params) ->
    atom_to_list(Kind) ++ ":" ++ atom_to_list(N) ++ "/" ++
        integer_to_list(length(Params)).

format_errors([]) -> "compile_error";
format_errors([{_File, ErrList} | _]) ->
    case ErrList of
        [{_Line, Mod, Desc} | _] ->
            lists:flatten(Mod:format_error(Desc));
        _ ->
            "compile_error"
    end.

make_temp_dir() ->
    %% PID-scoped path so concurrent runs (two devs, parallel CI
    %% shards) do not collide on a fixed /tmp directory.
    TmpRoot = os:getenv("TMPDIR", "/tmp"),
    Base = filename:join(TmpRoot, "rizer-spec-probe-" ++ os:getpid()),
    os:cmd("rm -rf " ++ Base),
    ok = file:make_dir(Base),
    Base.

strip_eol(Line) ->
    string:trim(Line, trailing, "\r\n").

hex_encode(Bytes) ->
    lists:flatten([io_lib:format("~2.16.0B", [B]) || B <- Bytes]).
