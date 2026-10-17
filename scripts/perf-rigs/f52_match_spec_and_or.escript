#!/usr/bin/env escript
%%! -noshell +S 1
%% Pinned-OTP control for the same committed populated-ETS fixture exports used
%% by the DREAM owning-crate benchmark.
-define(ROWS, 4096).
-define(REPEATS, 32).

main([Mode]) when
    Mode =:= "and";
    Mode =:= "or";
    Mode =:= "control"
->
    1 = erlang:system_info(schedulers),
    true = code:add_pathz(fixture_dir()),
    {module, f52_match_spec_and_or} = code:ensure_loaded(f52_match_spec_and_or),
    Function = function(Mode),
    Expected = ?ROWS * ?REPEATS,
    Expected = apply(f52_match_spec_and_or, Function, [?ROWS, ?REPEATS]),
    io:format(
        "schema=dreamvm-perf-v1 workload=f52-match-spec-and-or mode=~s "
        "rows=~B scans=~B row_evaluations=~B checked_result=ok~n",
        [Mode, ?ROWS, ?REPEATS, Expected]
    ),
    io:format(
        "work_digest=f52-match-spec-and-or:~s:~B:~B:~B~n",
        [Mode, ?ROWS, ?REPEATS, Expected]
    );
main(_) ->
    io:format(standard_error, "usage: f52_match_spec_and_or.escript and|or|control~n", []),
    halt(2).

function("and") -> and_count;
function("or") -> or_count;
function("control") -> control_count.

fixture_dir() ->
    Script = filename:absname(escript:script_name()),
    ScriptDir = filename:dirname(Script),
    Root = filename:absname(filename:join([ScriptDir, "..", ".."])),
    filename:join([Root, "crates", "dreamvm-test-fixtures", "fixtures"]).
