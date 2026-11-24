-module(dirty_cpu_schedulers_online).

-export([run/0, read/0, set_two/0]).

capture(F) ->
    try F() of
        Value -> {ok, Value}
    catch
        error:Reason -> {error, Reason}
    end.

settle() ->
    receive
    after 10 ->
        ok
    end.

run() ->
    Total = erlang:system_info(dirty_cpu_schedulers),
    Initial = erlang:system_info(dirty_cpu_schedulers_online),
    Prior2 = erlang:system_flag(dirty_cpu_schedulers_online, 2),
    settle(),
    Read2 = erlang:system_info(dirty_cpu_schedulers_online),
    Prior1 = erlang:system_flag(dirty_cpu_schedulers_online, 1),
    settle(),
    Read1 = erlang:system_info(dirty_cpu_schedulers_online),
    PriorMax = erlang:system_flag(dirty_cpu_schedulers_online, Total),
    settle(),
    ReadMax = erlang:system_info(dirty_cpu_schedulers_online),
    TotalAfter = erlang:system_info(dirty_cpu_schedulers),
    NormalPrior2 = erlang:system_flag(schedulers_online, 2),
    settle(),
    DirtyAfterNormal2 = erlang:system_info(dirty_cpu_schedulers_online),
    AboveNormal = capture(fun() ->
        erlang:system_flag(dirty_cpu_schedulers_online, Total)
    end),
    NormalPrior4 = erlang:system_flag(schedulers_online, 4),
    settle(),
    DirtyAfterNormal4 = erlang:system_info(dirty_cpu_schedulers_online),
    Result = {Total, Initial, Prior2, Read2, Prior1, Read1,
              PriorMax, ReadMax, TotalAfter,
              NormalPrior2, DirtyAfterNormal2, AboveNormal,
              NormalPrior4, DirtyAfterNormal4,
              capture(fun() ->
                  erlang:system_flag(dirty_cpu_schedulers_online, 0)
              end),
              capture(fun() ->
                  erlang:system_flag(dirty_cpu_schedulers_online, Total + 1)
              end),
              capture(fun() ->
                  erlang:system_flag(dirty_cpu_schedulers_online, -1)
              end),
              capture(fun() ->
                  erlang:system_flag(dirty_cpu_schedulers_online, wrong_type)
              end)},
    term_to_binary(Result).

read() ->
    erlang:system_info(dirty_cpu_schedulers_online).

set_two() ->
    erlang:system_flag(dirty_cpu_schedulers_online, 2).
