#!/usr/bin/env escript
%%! -noshell +S 1
%% Fixed-work dynamic calls to the F2 integer-to-float providers.
%% Every cycle dynamically applies math:sqrt/1, erlang:float/1, and erlang:'/'/2;
%% each returned float is checked by its independent IEEE-754 bit pattern.
%% Usage: small_integer_float_providers.escript small|float|boxed CYCLES
%% CYCLES is capped so one invocation cannot exceed 196608 provider calls.
-define(MAX_CYCLES, 65536).
-define(DIGEST_MASK, 16#ffffffffffffffff).

main([Mode, CyclesText]) ->
    1 = erlang:system_info(schedulers),
    Cycles = list_to_integer(CyclesText),
    true = (Cycles >= 1 andalso Cycles =< ?MAX_CYCLES),
    {Value, Denominator, ExpectedBits} = inputs(Mode),
    Providers = providers(Value, Denominator, ExpectedBits),
    Requested = Cycles * length(Providers),
    {Completed, Digest} = repeat(Cycles, Providers, 0, 0),
    Requested = Completed,
    ExpectedDigest = (Cycles * sum(ExpectedBits)) band ?DIGEST_MASK,
    ExpectedDigest = Digest,
    io:format(
        "schema=dreamvm-perf-v1 workload=f2-small-float-providers mode=~s "
        "cycles=~B providers_per_cycle=3 requested=~B completed=~B "
        "result_digest=~B full_results_checked=true~n",
        [Mode, Cycles, Requested, Completed, Digest]
    ),
    io:format(
        "work_digest=f2-small-float-providers:~s:~B:~B:~B~n",
        [Mode, Cycles, Completed, Digest]
    );
main(_) ->
    erlang:error(badarg).

inputs("small") ->
    {81, 9, [16#4022000000000000, 16#4054400000000000,
             16#4022000000000000]};
inputs("float") ->
    {81.0, 9.0, [16#4022000000000000, 16#4054400000000000,
                 16#4022000000000000]};
inputs("boxed") ->
    %% Both integers exceed the candidate's checked-i61 immediate range.
    {1 bsl 122, 1 bsl 61, [16#43c0000000000000, 16#4790000000000000,
                           16#43c0000000000000]}.

providers(Value, Denominator, [SqrtBits, FloatBits, DivisionBits]) ->
    [
        {math, sqrt, [Value], SqrtBits},
        {erlang, float, [Value], FloatBits},
        {erlang, '/', [Value, Denominator], DivisionBits}
    ].

repeat(0, _Providers, Completed, Digest) ->
    {Completed, Digest};
repeat(Cycles, Providers, Completed, Digest) ->
    {NextCompleted, NextDigest} = run_providers(Providers, Completed, Digest),
    repeat(Cycles - 1, Providers, NextCompleted, NextDigest).

run_providers([], Completed, Digest) ->
    {Completed, Digest};
run_providers([{Module, Function, Arguments, ExpectedBits} | Rest],
              Completed, Digest) ->
    Result = apply(Module, Function, Arguments),
    ActualBits = float_bits(Result),
    ExpectedBits = ActualBits,
    NextDigest = (Digest + ActualBits) band ?DIGEST_MASK,
    run_providers(Rest, Completed + 1, NextDigest).

float_bits(Value) when is_float(Value) ->
    <<Bits:64/unsigned-big-integer>> = <<Value:64/float-big>>,
    Bits.

sum([First, Second, Third]) ->
    First + Second + Third.
