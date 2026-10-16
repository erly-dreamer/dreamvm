#!/usr/bin/env escript
%%! -noshell +S 1 -pz crates/dreamvm-test-fixtures/fixtures
%% Normal value-expression consumer for the committed compare.beam fixture.
%% Append the fixture path after OTP libraries: this fixture includes
%% global.beam and must not shadow OTP's kernel global module.
%% The measured command includes escript startup, compare.beam loading, the
%% external compare:neq/2 call, per-result checks, recursion, and GC.
main([Operator, Shape, CallsText]) ->
    1 = erlang:system_info(schedulers),
    Calls = list_to_integer(CallsText),
    true = lists:member(Calls, fixed_counts(Shape)),
    {Left, Right, Loose, Exact} = operands(Shape),
    Expected = case Operator of "loose" -> Loose; "exact" -> Exact end,
    {Completed, Last} = case Operator of
        "loose" -> neq_loop(Calls, Left, Right, Expected, 0, undefined);
        "exact" -> exact_neq_loop(Calls, Left, Right, Expected, 0, undefined)
    end,
    Calls = Completed,
    true = (Last =:= Expected),
    io:format("schema=dreamvm-perf-v1 workload=scalar-inequality route=normal-value-fixture "
              "operator=~s shape=~s requested=~B completed=~B expected=~p last=~p "
              "every_result_verified=true~n",
              [Operator, Shape, Calls, Completed, Expected, Last]),
    io:format("work_digest=scalar-inequality:normal-value-fixture:~s:~s:~B~n",
              [Operator, Shape, Completed]).

%% Fixed work is selected before any measurement. Four-call runs are functional
%% smokes; the full count is held per input shape to keep the compound control
%% bounded while retaining sustained scalar and boxed paths.
fixed_counts("small-unequal") -> [4, 262144];
fixed_counts("compound32") -> [4, 32768];
fixed_counts("boxed-unequal") -> [4, 65536].

%% Independent expected values: do not derive them by calling the operator.
operands("small-unequal") -> {17, -19, true, true};
operands("compound32") ->
    {lists:seq(1, 32), [float(I) || I <- lists:seq(1, 32)], false, true};
operands("boxed-unequal") ->
    Big = 1 bsl 80,
    {Big, Big + 1, true, true}.

neq_loop(0, _Left, _Right, _Expected, Completed, Last) -> {Completed, Last};
neq_loop(Remaining, Left, Right, Expected, Completed, _Last) ->
    Result = compare:neq(Left, Right),
    true = (Result =:= Expected),
    neq_loop(Remaining - 1, Left, Right, Expected, Completed + 1, Result).

exact_neq_loop(0, _Left, _Right, _Expected, Completed, Last) -> {Completed, Last};
exact_neq_loop(Remaining, Left, Right, Expected, Completed, _Last) ->
    Result = compare:exact_neq(Left, Right),
    true = (Result =:= Expected),
    exact_neq_loop(Remaining - 1, Left, Right, Expected, Completed + 1, Result).
