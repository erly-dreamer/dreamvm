#!/usr/bin/env escript
%% round_trip_probe.erl -- round-trip validation for erly-core-erlang's
%% pretty-printer.
%%
%% Reads from stdin a series of blocks. Each block consists of:
%%   - A header line:  <description>
%%   - One or more lines of Core Erlang module source (render/1's output).
%%   - A sentinel line: ===END===
%%
%% Each block is pushed through OTP's own front end:
%%
%%   1. core_scan:string/1   -- the textual-format lexer.
%%   2. core_parse:parse/1   -- the Yacc grammar, yielding a c_module.
%%   3. compile:forms/2 with [from_core, binary] -- the real compiler
%%      entry point for .core input.
%%
%% and the probe emits one line per block:
%%
%%     <description>\tok\t<module_name>
%%
%% or, if any stage rejected the source:
%%
%%     <description>\terror:<stage>:<reason>
%%
%% With the `--call-floats` argument the probe additionally loads each
%% module and calls its exported /0 functions, emitting one extra line
%% per function:
%%
%%     <description>\tfloat\t<name>\t<value_bits_hex>\t<float_to_list(Value)>
%%
%% where value_bits_hex is the IEEE-754 bit pattern of the returned float
%% as 16 uppercase hex digits (so the Rust side compares bits, not
%% decimal text), and the last field is what OTP's float_to_list/1 -- the
%% BIF core_pp.erl itself uses for float literals -- makes of that value.
%% A caller that renders float literals the way core_pp does can
%% therefore assert text parity without hardcoding a table. A non-float
%% return value is reported as error:value:<term>; the flag exists for
%% the float-literal question and refuses to silently pass anything else.
%%
%% I/O protocol mirrors round_trip_probe.erl in the erl-ast oracle
%% directory. Direct-invoke: the Rust test shells out to `escript` rather
%% than going through a gen-* xtask command.
%%
%% Authority:
%%   ~/github/erlang/otp/lib/compiler/src/core_scan.erl
%%   ~/github/erlang/otp/lib/compiler/src/core_parse.yrl
%%   ~/github/erlang/otp/lib/compiler/src/core_pp.erl
%%
%% This probe runs against the mise.toml-pinned OTP version.

-mode(compile).

main(Args) ->
    CallFloats = lists:member("--call-floats", Args),
    process_blocks(CallFloats).

process_blocks(CallFloats) ->
    case read_block() of
        eof ->
            ok;
        {Desc, Lines} ->
            handle_block(Desc, string:join(Lines, "\n"), CallFloats),
            process_blocks(CallFloats)
    end.

%% Read one block: header line then source lines until ===END=== or eof.
read_block() ->
    case io:get_line('') of
        eof -> eof;
        Line -> read_source_lines(strip_eol(Line), [])
    end.

read_source_lines(Desc, Acc) ->
    case io:get_line('') of
        eof ->
            {Desc, lists:reverse(Acc)};
        Line ->
            case strip_eol(Line) of
                "===END===" -> {Desc, lists:reverse(Acc)};
                Stripped -> read_source_lines(Desc, [Stripped | Acc])
            end
    end.

handle_block(Desc, Source, CallFloats) ->
    case core_scan:string(Source) of
        {ok, Tokens, _EndLine} ->
            parse(Desc, Tokens, CallFloats);
        {error, Reason, _Line} ->
            fail(Desc, scan, Reason)
    end.

parse(Desc, Tokens, CallFloats) ->
    case core_parse:parse(Tokens) of
        {ok, CoreModule} ->
            %% Exports come from the parsed c_module rather than from
            %% module_info/1: compile:forms/2 with from_core does not
            %% synthesise module_info for a Core Erlang module (v3_core
            %% adds those on the Erlang-source path), so a loaded module
            %% has only the functions its source declared.
            Exports = [cerl:var_name(V) || V <- cerl:module_exports(CoreModule)],
            compile_core(Desc, CoreModule, Exports, CallFloats);
        {error, Reason} ->
            fail(Desc, parse, Reason)
    end.

compile_core(Desc, CoreModule, Exports, CallFloats) ->
    case compile:forms(CoreModule, [from_core, binary, return_errors]) of
        {ok, Mod, Beam} ->
            accept(Desc, Mod, Beam, Exports, CallFloats);
        {ok, Mod, Beam, _Warnings} ->
            accept(Desc, Mod, Beam, Exports, CallFloats);
        {error, Errors, _Warnings} ->
            fail(Desc, compile, Errors);
        error ->
            fail(Desc, compile, compile_failed)
    end.

accept(Desc, Mod, Beam, Exports, CallFloats) ->
    io:format("~s\tok\t~s~n", [Desc, Mod]),
    case CallFloats of
        false ->
            ok;
        true ->
            case code:load_binary(Mod, atom_to_list(Mod) ++ ".core", Beam) of
                {module, Mod} ->
                    [report(Desc, Mod, Name) || {Name, 0} <- Exports],
                    ok;
                {error, Reason} ->
                    fail(Desc, load, Reason)
            end
    end.

report(Desc, Mod, Name) ->
    case Mod:Name() of
        Value when is_float(Value) ->
            <<Bits:64>> = <<Value/float>>,
            io:format("~s\tfloat\t~s\t~16.16.0B\t~s~n",
                      [Desc, Name, Bits, float_to_list(Value)]);
        Other ->
            fail(Desc, value, {Name, Other})
    end.

fail(Desc, Stage, Reason) ->
    io:format("~s\terror:~s:~s~n",
              [Desc, Stage, lists:flatten(io_lib:format("~0p", [Reason]))]).

strip_eol(Line) ->
    string:trim(Line, trailing, "\r\n").
