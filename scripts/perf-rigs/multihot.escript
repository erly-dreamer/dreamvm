#!/usr/bin/env escript
%%! -noshell
%% Multi-hot-function workload for the S3_INLINE_BUDGET sweep (the unmeasured
%% half of the S3d policy debt). Unlike the single-hot-loop microbenches, this
%% drives MANY distinct hot heads, each fanning into several distinct leaves,
%% so the inline budget's size/eviction economics actually engage: a small
%% budget forces the heads' callees onto the native-call path (or rejects the
%% region), a large budget inlines everything at an i-cache cost that only a
%% many-hot-regions workload can expose. Usage: multihot.escript N
%% (iterations; ~2e5 is a few seconds). Prints a checksum + wall ms.
main([NS]) ->
    N = list_to_integer(NS),
    T0 = erlang:monotonic_time(millisecond),
    C = loop(N, 0),
    T1 = erlang:monotonic_time(millisecond),
    io:format("~p~n~pms~n", [C, T1 - T0]).

%% 8 distinct heads, round-robined so all stay hot; each head calls 3 distinct
%% leaves (24 leaf bodies total) with enough arithmetic per leaf that the
%% region is worth compiling.
loop(0, Acc) -> Acc;
loop(N, Acc) ->
    H = case N band 7 of
        0 -> h0(N); 1 -> h1(N); 2 -> h2(N); 3 -> h3(N);
        4 -> h4(N); 5 -> h5(N); 6 -> h6(N); _ -> h7(N)
    end,
    loop(N - 1, Acc + H).

h0(X) -> l00(X) + l01(X) + l02(X).
h1(X) -> l10(X) + l11(X) + l12(X).
h2(X) -> l20(X) + l21(X) + l22(X).
h3(X) -> l30(X) + l31(X) + l32(X).
h4(X) -> l40(X) + l41(X) + l42(X).
h5(X) -> l50(X) + l51(X) + l52(X).
h6(X) -> l60(X) + l61(X) + l62(X).
h7(X) -> l70(X) + l71(X) + l72(X).

l00(X) -> (X * 3 + 7) band 1023.  l01(X) -> (X * 5 + 11) band 2047.  l02(X) -> (X * 7 + 13) band 4095.
l10(X) -> (X * 11 + 3) band 1023. l11(X) -> (X * 13 + 5) band 2047.  l12(X) -> (X * 17 + 7) band 4095.
l20(X) -> (X * 19 + 23) band 1023. l21(X) -> (X * 23 + 29) band 2047. l22(X) -> (X * 29 + 31) band 4095.
l30(X) -> (X * 31 + 37) band 1023. l31(X) -> (X * 37 + 41) band 2047. l32(X) -> (X * 41 + 43) band 4095.
l40(X) -> (X * 43 + 47) band 1023. l41(X) -> (X * 47 + 53) band 2047. l42(X) -> (X * 53 + 59) band 4095.
l50(X) -> (X * 59 + 61) band 1023. l51(X) -> (X * 61 + 67) band 2047. l52(X) -> (X * 67 + 71) band 4095.
l60(X) -> (X * 71 + 73) band 1023. l61(X) -> (X * 73 + 79) band 2047. l62(X) -> (X * 79 + 83) band 4095.
l70(X) -> (X * 83 + 89) band 1023. l71(X) -> (X * 89 + 97) band 2047. l72(X) -> (X * 97 + 101) band 4095.
