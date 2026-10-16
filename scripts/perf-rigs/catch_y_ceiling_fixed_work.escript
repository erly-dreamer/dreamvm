#!/usr/bin/env escript
%%! -noshell +S 1
%% Fixed-work real-fixture consumer for the private catch Y-ceiling cursor.
%% The runner measures the whole DREAM CLI command; code-path setup and module
%% loading are explicit here and happen before the fixed workload loop.
-define(REPEATS, 8192).

main([Row]) when Row =:= "deep"; Row =:= "shallow" ->
    1 = erlang:system_info(schedulers),
    true = code:add_pathz(fixture_dir()),
    {module, try_after_reraise_class} =
        code:ensure_loaded(try_after_reraise_class),
    {Depth, Calls} = row(Row),
    Expected = {done, Depth, Calls},
    Result = try_after_reraise_class:repeat_nested_try(Calls, Depth),
    Expected = Result,
    {done, Depth, Completed} = Result,
    Calls = Completed,
    Digest = erlang:phash2(Expected, 16#100000000),
    io:format(
        "schema=dreamvm-perf-v1 workload=catch-y-ceiling row=~s depth=~B "
        "requested=~B completed=~B full_result_verified=true call_count_verified=true "
        "setup=code_path_and_module_load_outside_loop~n",
        [Row, Depth, Calls, Completed]
    ),
    io:format("work_digest=catch-y-ceiling:~s:~B:~B:~B~n",
              [Row, Depth, Calls, Digest]);
main(_) ->
    io:format(standard_error, "usage: catch_y_ceiling_fixed_work.escript deep|shallow~n", []),
    halt(2).

row("deep") -> {256, ?REPEATS};
row("shallow") -> {1, ?REPEATS}.

fixture_dir() ->
    Script = filename:absname(escript:script_name()),
    ScriptDir = filename:dirname(Script),
    Root = filename:absname(filename:join([ScriptDir, "..", ".."])),
    filename:join([Root, "crates", "dreamvm-test-fixtures", "fixtures"]).
