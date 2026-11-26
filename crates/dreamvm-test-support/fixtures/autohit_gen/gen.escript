#!/usr/bin/env escript
%%% Regenerates the erl_debugger AUTO-HIT fixture:
%%%
%%%   erl_debugger_autohit_test.beam -- module erl_debugger_autohit_test,
%%%     compiled with `erlc +beam_debug_info` so target/1's body carries the
%%%     `debug_line` markers the line-level debugger installs breakpoints on.
%%%
%%%   erl_debugger_breakpoints_test.beam -- module erl_debugger_breakpoints_test,
%%%     same compile options; covers erl_debugger:breakpoints/1,3 enumeration
%%%     and breakpoint/3's line-level verdict taxonomy.
%%%
%%% This is NOT a plain-erlc fixture (plain erlc would drop the debug_line
%%% opcodes), so it lives here under an escript recipe rather than in sources/.
%%% `deterministic` keeps build-local source paths out of the committed bytes.
%%%
%%% Regenerate with the mise-pinned OTP, from this directory:
%%%   mise exec -- escript gen.escript
%%%   cp erl_debugger_autohit_test.beam ../ && git add -f ../erl_debugger_autohit_test.beam
%%%   cargo xtask refresh-fixture-provenance
main(_) ->
    {ok, erl_debugger_autohit_test, Bin} =
        compile:file("erl_debugger_autohit_test",
                     [beam_debug_info, binary, deterministic, report_errors]),
    ok = file:write_file("erl_debugger_autohit_test.beam", Bin),
    io:format("wrote erl_debugger_autohit_test.beam (~p bytes)~n", [byte_size(Bin)]),

    {ok, erl_debugger_breakpoints_test, BpBin} =
        compile:file("erl_debugger_breakpoints_test",
                     [beam_debug_info, binary, deterministic, report_errors]),
    ok = file:write_file("erl_debugger_breakpoints_test.beam", BpBin),
    io:format("wrote erl_debugger_breakpoints_test.beam (~p bytes)~n",
              [byte_size(BpBin)]),
    ok.
