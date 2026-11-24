%% Fixed-work real BEAM input for selected ETF fun-environment projection.
%%
%% Each row creates a local closure with exactly the named number of runtime
%% captures, checks fun_info/2's environment, then serializes that same closure
%% repeatedly and compares every full binary with the first serialization.
-module(term_to_binary_fun_environment_test).
-export([work/2]).

-define(REPETITIONS, 256).

work(empty, _Seed) -> run(fun() -> no_captures end, 0);
work(one, Seed) -> work_one(Seed);
work(eight, Seed) -> work_eight(Seed);
work(thirtytwo, Seed) -> work_thirtytwo(Seed);
work(sixtyfour, Seed) -> work_sixtyfour(Seed).
work_one(Seed) ->
    V1 = Seed + 1,
    run(fun() -> V1 end, 1).

work_eight(Seed) ->
    V1 = Seed + 1,
    V2 = Seed + 2,
    V3 = Seed + 3,
    V4 = Seed + 4,
    V5 = Seed + 5,
    V6 = Seed + 6,
    V7 = Seed + 7,
    V8 = Seed + 8,
    run(fun() -> {V1, V2, V3, V4, V5, V6, V7, V8} end, 8).

work_thirtytwo(Seed) ->
    V1 = Seed + 1,
    V2 = Seed + 2,
    V3 = Seed + 3,
    V4 = Seed + 4,
    V5 = Seed + 5,
    V6 = Seed + 6,
    V7 = Seed + 7,
    V8 = Seed + 8,
    V9 = Seed + 9,
    V10 = Seed + 10,
    V11 = Seed + 11,
    V12 = Seed + 12,
    V13 = Seed + 13,
    V14 = Seed + 14,
    V15 = Seed + 15,
    V16 = Seed + 16,
    V17 = Seed + 17,
    V18 = Seed + 18,
    V19 = Seed + 19,
    V20 = Seed + 20,
    V21 = Seed + 21,
    V22 = Seed + 22,
    V23 = Seed + 23,
    V24 = Seed + 24,
    V25 = Seed + 25,
    V26 = Seed + 26,
    V27 = Seed + 27,
    V28 = Seed + 28,
    V29 = Seed + 29,
    V30 = Seed + 30,
    V31 = Seed + 31,
    V32 = Seed + 32,
    run(
        fun() ->
            {
                V1, V2, V3, V4, V5, V6, V7, V8,
                V9, V10, V11, V12, V13, V14, V15, V16,
                V17, V18, V19, V20, V21, V22, V23, V24,
                V25, V26, V27, V28, V29, V30, V31, V32
            }
        end,
        32
    ).

work_sixtyfour(Seed) ->
    V1 = Seed + 1,
    V2 = Seed + 2,
    V3 = Seed + 3,
    V4 = Seed + 4,
    V5 = Seed + 5,
    V6 = Seed + 6,
    V7 = Seed + 7,
    V8 = Seed + 8,
    V9 = Seed + 9,
    V10 = Seed + 10,
    V11 = Seed + 11,
    V12 = Seed + 12,
    V13 = Seed + 13,
    V14 = Seed + 14,
    V15 = Seed + 15,
    V16 = Seed + 16,
    V17 = Seed + 17,
    V18 = Seed + 18,
    V19 = Seed + 19,
    V20 = Seed + 20,
    V21 = Seed + 21,
    V22 = Seed + 22,
    V23 = Seed + 23,
    V24 = Seed + 24,
    V25 = Seed + 25,
    V26 = Seed + 26,
    V27 = Seed + 27,
    V28 = Seed + 28,
    V29 = Seed + 29,
    V30 = Seed + 30,
    V31 = Seed + 31,
    V32 = Seed + 32,
    V33 = Seed + 33,
    V34 = Seed + 34,
    V35 = Seed + 35,
    V36 = Seed + 36,
    V37 = Seed + 37,
    V38 = Seed + 38,
    V39 = Seed + 39,
    V40 = Seed + 40,
    V41 = Seed + 41,
    V42 = Seed + 42,
    V43 = Seed + 43,
    V44 = Seed + 44,
    V45 = Seed + 45,
    V46 = Seed + 46,
    V47 = Seed + 47,
    V48 = Seed + 48,
    V49 = Seed + 49,
    V50 = Seed + 50,
    V51 = Seed + 51,
    V52 = Seed + 52,
    V53 = Seed + 53,
    V54 = Seed + 54,
    V55 = Seed + 55,
    V56 = Seed + 56,
    V57 = Seed + 57,
    V58 = Seed + 58,
    V59 = Seed + 59,
    V60 = Seed + 60,
    V61 = Seed + 61,
    V62 = Seed + 62,
    V63 = Seed + 63,
    V64 = Seed + 64,
    run(
        fun() ->
            {
                V1, V2, V3, V4, V5, V6, V7, V8,
                V9, V10, V11, V12, V13, V14, V15, V16,
                V17, V18, V19, V20, V21, V22, V23, V24,
                V25, V26, V27, V28, V29, V30, V31, V32,
                V33, V34, V35, V36, V37, V38, V39, V40,
                V41, V42, V43, V44, V45, V46, V47, V48,
                V49, V50, V51, V52, V53, V54, V55, V56,
                V57, V58, V59, V60, V61, V62, V63, V64
            }
        end,
        64
    ).

run(Fun, ExpectedEnvironmentLength) ->
    {env, Environment} = erlang:fun_info(Fun, env),
    ExpectedEnvironmentLength = length(Environment),
    ExpectedBinary = term_to_binary(Fun),
    ExpectedValue = Fun(),
    RoundTripped = binary_to_term(ExpectedBinary),
    ExpectedValue = RoundTripped(),
    TotalBytes = repeat(?REPETITIONS - 1, Fun, ExpectedBinary, byte_size(ExpectedBinary)),
    {?REPETITIONS, ExpectedEnvironmentLength, byte_size(ExpectedBinary),
     TotalBytes, ExpectedValue, ExpectedBinary}.

repeat(0, _Fun, _ExpectedBinary, TotalBytes) ->
    TotalBytes;
repeat(Count, Fun, ExpectedBinary, TotalBytes) ->
    ExpectedBinary = term_to_binary(Fun),
    repeat(Count - 1, Fun, ExpectedBinary, TotalBytes + byte_size(ExpectedBinary)).
