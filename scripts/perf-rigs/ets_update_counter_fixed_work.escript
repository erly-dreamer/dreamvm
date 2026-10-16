#!/usr/bin/env escript
%%! -noshell +S 1
%% Fixed-work real ETS counter consumer. The CLI run includes startup,
%% escript compilation, table setup, the checked loop, and shutdown.
-define(ITERATIONS, 65536).

main([Mode]) when
    Mode =:= "small-positive";
    Mode =:= "small-negative";
    Mode =:= "large-fallback"
->
    1 = erlang:system_info(schedulers),
    {Initial, Delta} = workload(Mode),
    Table = ets:new(ets_update_counter_fixed_work, [set]),
    true = ets:insert(Table, {counter, Initial}),
    Expected = Initial + Delta * ?ITERATIONS,
    Expected = repeat(?ITERATIONS, Table, Delta, Initial),
    [{counter, Expected}] = ets:lookup(Table, counter),
    io:format(
        "schema=dreamvm-perf-v1 workload=ets-update-counter "
        "mode=~s iterations=~B completed=~B checked_result=ok~n",
        [Mode, ?ITERATIONS, ?ITERATIONS]
    ),
    io:format(
        "work_digest=ets-update-counter:~s:~B:~B~n",
        [Mode, ?ITERATIONS, Expected]
    );
main(_) ->
    io:format(
        standard_error,
        "usage: ets_update_counter_fixed_work.escript small-positive|small-negative|large-fallback~n",
        []
    ),
    halt(2).

workload("small-positive") ->
    {0, 1};
workload("small-negative") ->
    {0, -1};
workload("large-fallback") ->
    {1 bsl 130, 1}.

repeat(0, _Table, _Delta, Value) ->
    Value;
repeat(Remaining, Table, Delta, Value) ->
    Next = Value + Delta,
    Next = ets:update_counter(Table, counter, Delta),
    repeat(Remaining - 1, Table, Delta, Next).
