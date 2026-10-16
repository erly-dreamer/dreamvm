#!/usr/bin/env escript
%%! -noshell +S 1
%% Fixed-work real-fixture consumer for F-0015. The generic runner measures
%% the whole DREAM CLI process: boot, escript compilation, fixture loading and
%% lowering, the checked loop, and shutdown. It is not an in-VM-only timer.
-define(ITERATIONS, 8192).

main([Mode]) when Mode =:= "dynamic"; Mode =:= "lexical" ->
    1 = erlang:system_info(schedulers),
    true = code:add_pathz(fixture_dir()),
    {module, selected_process_dictionary} =
        code:ensure_loaded(selected_process_dictionary),
    Run = entry(Mode),
    Completed = repeat(?ITERATIONS, Run, 0),
    ?ITERATIONS = Completed,
    io:format(
        "schema=dreamvm-perf-v1 workload=selected-process-dictionary "
        "mode=~s iterations=~B completed=~B checked_result=ok~n",
        [Mode, ?ITERATIONS, Completed]
    ),
    io:format(
        "work_digest=selected-process-dictionary:~s:~B:ok~n",
        [Mode, Completed]
    );
main(_) ->
    io:format(standard_error, "usage: selected_process_dictionary_fixed_work.escript dynamic|lexical~n", []),
    halt(2).

entry("dynamic") ->
    fun selected_process_dictionary:run/0;
entry("lexical") ->
    fun selected_process_dictionary:run_direct/0.

repeat(0, _Run, Completed) ->
    Completed;
repeat(Remaining, Run, Completed) ->
    ok = Run(),
    repeat(Remaining - 1, Run, Completed + 1).

fixture_dir() ->
    Script = filename:absname(escript:script_name()),
    ScriptDir = filename:dirname(Script),
    Root = filename:absname(filename:join([ScriptDir, "..", ".."])),
    filename:join([Root, "crates", "dreamvm-test-fixtures", "fixtures"]).
