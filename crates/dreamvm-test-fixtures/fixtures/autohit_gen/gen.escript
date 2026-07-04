#!/usr/bin/env escript
%%% Regenerates the erl_debugger AUTO-HIT fixture:
%%%
%%%   erl_debugger_autohit_test.beam -- module erl_debugger_autohit_test,
%%%     compiled with `erlc +beam_debug_info` so target/1's body carries the
%%%     `debug_line` markers the line-level debugger installs breakpoints on.
%%%
%%% This is NOT a plain-erlc fixture (plain erlc would drop the debug_line
%%% opcodes), so it lives here under an escript recipe rather than in sources/.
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
    ok.
