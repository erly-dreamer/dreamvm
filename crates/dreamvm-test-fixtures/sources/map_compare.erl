%% map_compare.erl -- Chain T fixture: map equality across construction paths.
%%
%% Tests that two maps with the same logical content compare equal under both
%% `=:=` (exact equality) and `==` (loose equality) regardless of how they
%% were built. This guards against DREAM's two-representation system
%% (Repr::Map for <=32 entries, Repr::HamtMap for >32 entries) producing
%% inconsistent equality results.
%%
%% OTP guarantee: two maps are =:= iff they have identical key-value pairs
%% (key equality by =:=, value equality by =:=). The OTP spec is silent on
%% internal representation; two maps may use different representations and
%% still be =:=.
%%
%% Returns: ok iff all comparisons produce expected results.
-module(map_compare).
-export([run/0]).

run() ->
    %% Small map (<=32 entries): both paths should produce the same map.
    SmallA = maps:from_list([{I, I*2} || I <- lists:seq(1, 10)]),
    SmallB = maps:from_list(lists:reverse([{I, I*2} || I <- lists:seq(1, 10)])),
    true  = (SmallA =:= SmallB),
    true  = (SmallA == SmallB),

    %% Large map (>32 entries): check equality across construction paths.
    LargeA = maps:from_list([{I, I*3} || I <- lists:seq(1, 50)]),
    LargeB = maps:from_list(lists:reverse([{I, I*3} || I <- lists:seq(1, 50)])),
    true  = (LargeA =:= LargeB),
    true  = (LargeA == LargeB),

    %% Cross-size comparison: a map with 32 entries vs 33 entries must not be equal.
    Map32 = maps:from_list([{I, I} || I <- lists:seq(1, 32)]),
    Map33 = maps:from_list([{I, I} || I <- lists:seq(1, 33)]),
    false = (Map32 =:= Map33),

    %% Maps with different values must not be equal.
    MapV1 = maps:from_list([{I, I}    || I <- lists:seq(1, 40)]),
    MapV2 = maps:from_list([{I, I+1}  || I <- lists:seq(1, 40)]),
    false = (MapV1 =:= MapV2),

    ok.
