#!/usr/bin/env escript
%%% Regenerates the coverage-instrumentation opcode fixtures:
%%%
%%%   cover_compiled.beam      -- module cover_target, as produced by
%%%                               cover:compile_beam/1 (OTP 27+ native coverage:
%%%                               `executable_line` markers, force_line_counters).
%%%   debug_line_compiled.beam -- module debug_line_target, as produced by
%%%                               `erlc +beam_debug_info` (`debug_line` markers
%%%                               for the line debugger).
%%%
%%% Distinct module names are deliberate: the loader registry-completeness test
%%% registers every fixture into one ModuleRegistry keyed by module name, so two
%%% fixtures sharing a name would collide. The bodies of cover_target.erl and
%%% debug_line_target.erl are identical (regenerate the latter via
%%% `sed 's/-module(cover_target)/-module(debug_line_target)/' ...`).
%%%
%%% Compiled against the mise.toml-pinned OTP. Run from this directory with the
%%% pinned toolchain:
%%%
%%%   mise exec -- escript gen_cover_fixtures.escript
%%%
%%% then copy the two .beam files up into ../ (the fixtures dir) and
%%% `git add -f` them (*.beam is gitignored). These are NOT plain-erlc
%%% fixtures, so they deliberately live outside sources/ (which
%%% `cargo xtask gen-fixtures` would recompile with plain erlc, erasing the
%%% coverage opcodes).
%%%
%%% Both compile calls pass `deterministic`, so the committed bytes carry no
%%% build-local source path or option list and are reproducible by this recipe
%%% under the pinned toolchain.
main(_) ->
    %% cover:compile_beam needs a debug_info-bearing .beam on disk first.
    {ok, cover_target} = compile:file("cover_target",
                                      [deterministic, debug_info, report_errors]),
    {ok, cover_target} = cover:compile_beam(cover_target),
    [{cover_target, Bin}] = ets:lookup(cover_binary_code_table, cover_target),
    ok = file:write_file("cover_compiled.beam", Bin),

    %% debug_line variant: the line-level debugger instrumentation. Distinct
    %% module (debug_line_target) so both fixtures coexist in one registry.
    {ok, debug_line_target, DbgBin} =
        compile:file("debug_line_target",
                     [deterministic, beam_debug_info, binary, report_errors]),
    ok = file:write_file("debug_line_compiled.beam", DbgBin),

    io:format("wrote cover_compiled.beam (~p bytes) + "
              "debug_line_compiled.beam (~p bytes)~n",
              [byte_size(Bin), byte_size(DbgBin)]),
    ok.
