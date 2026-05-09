#!/usr/bin/env escript
%%! -noshell
%%
%% probe.erl -- Core Erlang oracle probe.
%%
%% Usage: escript probe.erl <input.erl> <output_dir>
%%
%% For the given Erlang source file:
%%   1. Parses and compiles the source via epp + compile:forms/2 with
%%      [to_core, binary, no_copt] to obtain a c_module in pre-optimisation form.
%%   2. Writes <output_dir>/<stem>.cmodule.etf.hex -- term_to_binary/1 of the
%%      c_module, hex-encoded (two hex chars per byte, no separators).
%%      This is the v0.1 oracle output; tests/oracle.rs asserts structural
%%      properties on the decoded Module.
%%   3. Writes <output_dir>/<stem>.core.txt -- core_pp:format/1 of the c_module,
%%      as a UTF-8 text file.
%%      NOTE: the .core.txt outputs are committed reference material for the
%%      deferred text-parser follow-on (see docs/crates/rizer-core-erlang.md,
%%      Deferred section). They are not asserted at v0.1.
%%
%% The probe is called once per input by `cargo xtask gen-core-erlang-oracle`.
%%
%% Authority:
%%   OTP compile module documentation.
%%   ~/github/erlang/otp/lib/compiler/src/core_pp.erl
%%
%% This probe runs against the mise.toml-pinned OTP version.

main([InputFile, OutputDir]) ->
    Stem = filename:basename(InputFile, ".erl"),

    %% Parse the source file.
    case epp:parse_file(InputFile, []) of
        {ok, Forms} ->
            %% Compile to Core Erlang (no_copt = pre-optimisation form).
            case compile:forms(Forms, [to_core, binary, no_copt, return_errors]) of
                {ok, _ModName, CoreModule} ->
                    write_outputs(Stem, CoreModule, OutputDir);
                {ok, _ModName, CoreModule, _Warnings} ->
                    write_outputs(Stem, CoreModule, OutputDir);
                {error, Errors, _Warnings} ->
                    io:format(standard_error, "compile error for ~s: ~p~n",
                              [InputFile, Errors]),
                    halt(1)
            end;
        {error, Reason} ->
            io:format(standard_error, "epp:parse_file error for ~s: ~p~n",
                      [InputFile, Reason]),
            halt(1)
    end;
main(_) ->
    io:format(standard_error, "usage: probe.erl <input.erl> <output_dir>~n", []),
    halt(1).

write_outputs(Stem, CoreModule, OutputDir) ->
    %% Write ETF hex file.
    Etf = erlang:term_to_binary(CoreModule),
    Hex = lists:flatten([io_lib:format("~2.16.0B", [B]) || <<B>> <= Etf]),
    EtfPath = filename:join(OutputDir, Stem ++ ".cmodule.etf.hex"),
    ok = file:write_file(EtfPath, Hex),
    io:format("wrote ~s~n", [EtfPath]),

    %% Write Core Erlang text file.
    CoreText = core_pp:format(CoreModule),
    TxtPath = filename:join(OutputDir, Stem ++ ".core.txt"),
    ok = file:write_file(TxtPath, unicode:characters_to_binary(CoreText)),
    io:format("wrote ~s~n", [TxtPath]).
