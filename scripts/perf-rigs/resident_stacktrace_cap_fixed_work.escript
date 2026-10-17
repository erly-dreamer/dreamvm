#!/usr/bin/env escript
%%! -noshell +S 1
%% Fixed-work OTP control for the owning-interpreter stacktrace-cap consumer.
%% The fixture owns all repeated errors; one complete first trace is returned
%% as ETF bytes so the Rust Harness and OTP outputs can be compared exactly.

main([RowText]) when
    RowText =:= "deep-default";
    RowText =:= "deep-cap-one";
    RowText =:= "full-depth";
    RowText =:= "shallow-default"
->
    1 = erlang:system_info(schedulers),
    true = code:add_pathz(fixture_dir()),
    {module, try_after_reraise_class} =
        code:ensure_loaded(try_after_reraise_class),
    {Row, ChainDepth, BacktraceDepth} = row(RowText),
    {f19_stacktrace_capture, Row, ChainDepth, BacktraceDepth, Requested,
     Completed, SampleFrames, SampleEtf} =
        try_after_reraise_class:stacktrace_capture_fixed_work(
            Row, f19_invalid_abs),
    1024 = Requested,
    Requested = Completed,
    true = SampleFrames > 0,
    true = SampleFrames =< BacktraceDepth,
    check_row(Row, ChainDepth, BacktraceDepth, SampleFrames),
    io:format(
        "schema=dreamvm-perf-v1 workload=resident-stacktrace-cap row=~s "
        "chain_depth=~B backtrace_depth=~B requested=~B completed=~B "
        "sample_frames=~B trace_control=complete-etf~n",
        [RowText, ChainDepth, BacktraceDepth, Requested, Completed, SampleFrames]
    ),
    io:format("stacktrace_sample_etf=~s~n", [hex(SampleEtf)]),
    io:format(
        "work_digest=resident-stacktrace-cap:~s:~B:~B:~B:~B:~B~n",
        [RowText, ChainDepth, BacktraceDepth, Requested, Completed, SampleFrames]
    );
main(_) ->
    io:format(
        standard_error,
        "usage: resident_stacktrace_cap_fixed_work.escript "
        "deep-default|deep-cap-one|full-depth|shallow-default~n",
        []
    ),
    halt(2).

row("deep-default") ->
    {deep_default, 256, 8};
row("deep-cap-one") ->
    {deep_cap_one, 256, 1};
row("full-depth") ->
    {full_depth, 64, 128};
row("shallow-default") ->
    {shallow_default, 1, 8}.

check_row(deep_default, 256, 8, 8) ->
    ok;
check_row(deep_cap_one, 256, 1, 1) ->
    ok;
check_row(full_depth, ChainDepth, 128, SampleFrames)
  when ChainDepth =:= 64, SampleFrames > ChainDepth ->
    ok;
check_row(shallow_default, 1, 8, SampleFrames)
  when SampleFrames < 8 ->
    ok.

hex(<<>>) ->
    [];
hex(<<Byte:8, Rest/binary>>) ->
    [hex_digit(Byte bsr 4), hex_digit(Byte band 16#0f) | hex(Rest)].

hex_digit(Nibble) when Nibble < 10 ->
    $0 + Nibble;
hex_digit(Nibble) ->
    $a + Nibble - 10.

fixture_dir() ->
    Script = filename:absname(escript:script_name()),
    ScriptDir = filename:dirname(Script),
    Root = filename:absname(filename:join([ScriptDir, "..", ".."])),
    filename:join([Root, "crates", "dreamvm-test-fixtures", "fixtures"]).
