#!/usr/bin/env escript
%%! -noshell +S 1
%% Fixed-work dynamic calls into the seven small-integer provider candidates.
%% The outer wall measurement includes VM startup, apply, recursion, exact
%% result checks, and the fixed promotion/error controls below. Both modes use
%% the same call count and loop; only their fixed argument/result cases differ.
-define(CYCLES, 16384).
-define(PROVIDERS, 7).
-define(PAYLOAD, (1 bsl 90)).

main(["small"]) ->
    1 = erlang:system_info(schedulers),
    run(small, small_cases(), 50);
main(["boxed"]) ->
    1 = erlang:system_info(schedulers),
    P = ?PAYLOAD,
    run(boxed, boxed_cases(), P + (1 bsl 87) + 1).

run(Mode, Cases, ExpectedSumPerCycle) ->
    {Completed, Sum} = repeat(?CYCLES, Cases, 0, 0),
    ExpectedCalls = ?CYCLES * ?PROVIDERS,
    ExpectedCalls = Completed,
    ExpectedSum = ?CYCLES * ExpectedSumPerCycle,
    ExpectedSum = Sum,
    ControlsVerified = controls(),
    9 = ControlsVerified,
    io:format(
        "schema=dreamvm-perf-v1 workload=f1-small-integer-providers mode=~s "
        "cycles=~B providers=~B requested=~B completed=~B result_sum=~B "
        "controls_verified=~B full_results_checked=true~n",
        [atom_to_list(Mode), ?CYCLES, ?PROVIDERS, ExpectedCalls, Completed,
         Sum, ControlsVerified]
    ).

small_cases() ->
    [
        {'div', [84, 7], 12},
        {'rem', [-85, 7], -1},
        {'-', [17], -17},
        {abs, [-17], 17},
        {'bor', [16, 8], 24},
        {'bxor', [24, 8], 16},
        {'bnot', [0], -1}
    ].

boxed_cases() ->
    P = ?PAYLOAD,
    [
        {'div', [P, 8], (1 bsl 87)},
        {'rem', [P, 7], 1},
        {'-', [P], -P},
        {abs, [-P], P},
        {'bor', [P, 1], P + 1},
        {'bxor', [P + 1, 1], P},
        {'bnot', [P], -P - 1}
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
    Minimum = -(1 bsl 60),
    check('div', [Minimum, -1], -Minimum),
    check('rem', [Minimum, -1], 0),
    check('-', [Minimum], -Minimum),
    check(abs, [Minimum], -Minimum),
    check_error('div', [1, 0], badarith),
    check_error('rem', [1, 0], badarith),
    check_error('bor', [not_integer, 1], badarith),
    check_error('bnot', [not_integer], badarith),
    check_error(abs, [not_integer], badarg),
    9.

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
