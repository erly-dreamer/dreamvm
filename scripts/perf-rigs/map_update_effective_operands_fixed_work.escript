#!/usr/bin/env escript
%%! -noshell +S 1
%% Fixed-work real-fixture consumer for selected map-update rows.
%% The target row uses 16 atom keys and 16 distinct compound values.
-define(ITERATIONS, 8192).

main([Row])
  when Row =:= "literal-control";
       Row =:= "literal-values-16";
       Row =:= "runtime-smallint" ->
    1 = erlang:system_info(schedulers),
    true = code:add_pathz(fixture_dir()),
    {module, map_ops_test} = code:ensure_loaded(map_ops_test),
    {Completed, Digest, BaseEntries, ResultMapSize} =
        map_ops_test:map_update_effective_operands_fixed_work(
            list_to_existing_atom(Row)
        ),
    ?ITERATIONS = Completed,
    ExpectedDigest = expected_digest(Row),
    ExpectedDigest = Digest,
    io:format(
        "schema=dreamvm-perf-v1 workload=map-update-effective-operands "
        "row=~s iterations=~B completed=~B checked_result=ok "
        "base_entries=~p result_map_size=~p~n",
        [Row, ?ITERATIONS, Completed, BaseEntries, ResultMapSize]
    ),
    io:format(
        "work_digest=map-update-effective-operands:~s:~B:~B~n",
        [Row, Completed, Digest]
    );
main(_) ->
    io:format(
        standard_error,
        "usage: map_update_effective_operands_fixed_work.escript "
        "literal-control|literal-values-16|runtime-smallint~n",
        []
    ),
    halt(2).

expected_digest("literal-control") -> 92451170;
expected_digest("literal-values-16") -> 130042447;
expected_digest("runtime-smallint") -> 105211109.

fixture_dir() ->
    Script = filename:absname(escript:script_name()),
    ScriptDir = filename:dirname(Script),
    Root = filename:absname(filename:join([ScriptDir, "..", ".."])),
    filename:join([Root, "crates", "dreamvm-test-fixtures", "fixtures"]).
