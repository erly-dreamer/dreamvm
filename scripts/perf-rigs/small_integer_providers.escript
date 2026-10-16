#!/usr/bin/env escript
%%! -noshell +S 1
%% Fixed-work dynamic calls into the seven small-integer provider candidates.
%% The outer wall measurement includes VM startup, apply, recursion, exact
%% result checks, and the fixed boxed/error controls below.
-define(CYCLES, 16384).
-define(PROVIDERS, 7).

main([]) ->
    1 = erlang:system_info(schedulers),
    Cases = small_cases(),
    {Completed, Sum} = repeat(?CYCLES, Cases, 0, 0),
    ExpectedCalls = ?CYCLES * ?PROVIDERS,
    ExpectedCalls = Completed,
    ExpectedSum = ?CYCLES * 50,
    ExpectedSum = Sum,
    ControlsVerified = controls(),
    12 = ControlsVerified,
    io:format(
        "schema=dreamvm-perf-v1 workload=f1-small-integer-providers "
        "cycles=~B providers=~B requested=~B completed=~B result_sum=~B "
        "controls_verified=~B full_results_checked=true~n",
        [?CYCLES, ?PROVIDERS, ExpectedCalls, Completed, Sum, ControlsVerified]
    ).

small_cases() ->
    [
        {'div', [84, 7], 12},
        {'rem', [-85, 7], -1},
        {'-', [17], -17},
        {abs, [-17], 17},
        {bor, [16, 8], 24},
        {bxor, [24, 8], 16},
        {'bnot', [0], -1}
    ].

repeat(0, _Cases, Completed, Sum) ->
    {Completed, Sum};
repeat(Cycles, Cases, Completed, Sum) ->
    {NextCompleted, NextSum} = run_cases(Cases, Completed, Sum),
    repeat(Cycles - 1, Cases, NextCompleted, NextSum).

run_cases([], Completed, Sum) ->
    {Completed, Sum};
run_cases([{Function, Arguments, Expected} | Rest], Completed, Sum) ->
    Result = apply(erlang, Function, Arguments),
    Expected = Result,
    run_cases(Rest, Completed + 1, Sum + Result).

controls() ->
    Large = 1 bsl 90,
    Minimum = -(1 bsl 60),
    check('div', [Minimum, -1], -Minimum),
    check('rem', [Minimum, -1], 0),
    check('-', [Minimum], -Minimum),
    check(abs, [Minimum], -Minimum),
    check('div', [Large, 3], Large div 3),
    check(bor, [Large, 1], Large + 1),
    check('bnot', [Large], -Large - 1),
    check_error('div', [1, 0], badarith),
    check_error('rem', [1, 0], badarith),
    check_error(bor, [not_integer, 1], badarith),
    check_error('bnot', [not_integer], badarith),
    check_error(abs, [not_integer], badarg),
    12.

check(Function, Arguments, Expected) ->
    Expected = apply(erlang, Function, Arguments),
    ok.

check_error(Function, Arguments, ExpectedReason) ->
    ExpectedReason =
        try apply(erlang, Function, Arguments) of
            _ -> unexpected_success
        catch
            error:Reason -> Reason
        end,
    ok.
