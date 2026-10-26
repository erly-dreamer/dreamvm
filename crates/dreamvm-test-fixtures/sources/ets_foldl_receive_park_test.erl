%% ETS fold callbacks using zero and positive receive timeouts.
%% The zero-timeout entry checks the callback result without requiring a
%% scheduler park. The positive-timeout entry provides an observable wait
%% for callback-return and retained argument-span tests.
-module(ets_foldl_receive_park_test).
%% The positive timeout leaves the real fold callback observable while it waits.
-export([fold_with_after_zero/0, fold_with_callback_wait/0]).

fold_with_after_zero() ->
    Tab = ets:new(t, [ordered_set]),
    lists:foreach(fun(I) -> ets:insert(Tab, {I, I * 10}) end,
                  lists:seq(1, 5)),
    Result = ets:foldl(
        fun({_Key, Val}, Acc) ->
            receive after 0 -> ok end,
            [Val | Acc]
        end,
        [],
        Tab),
    ets:delete(Tab),
    Result.

fold_with_callback_wait() ->
    Tab = ets:new(t, [ordered_set]),
    true = ets:insert(Tab, {key, value}),
    Result = ets:foldl(
        fun(_Entry, Acc) ->
            receive after 10 -> ok end,
            Acc + 1
        end,
        0,
        Tab),
    ets:delete(Tab),
    Result.
