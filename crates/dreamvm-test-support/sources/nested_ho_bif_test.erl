%% #135 nested-HO-BIF stack regression pin.
%%
%% Before #135, `Process.pending_apply_fun` was a single `Option` slot.
%% A nested HO BIF call (outer ets:foldl whose closure calls inner ets:foldl)
%% would overwrite the outer continuation when the inner fold installed its
%% own -- producing a wrong result or a crash on the second outer iteration.
%%
%% After #135, `pending_apply_fun` is a `Vec<PendingApplyFun>` (LIFO stack):
%% the inner fold pushes its continuation on top of the outer's entry; when
%% the inner sentinel fires, only the inner entry is popped; the outer entry
%% survives below it. Both folds complete correctly.
%%
%% Test shape:
%%
%%   OuterTab = ordered_set of {1, 10}, {2, 20}, {3, 30}
%%   InnerTab = ordered_set of {a, 1}, {b, 2}, {c, 3}  (sum = 6)
%%
%%   nested_foldl/0:
%%     ets:foldl(fun({_Key, OutVal}, OuterAcc) ->
%%         InnerSum = ets:foldl(fun({_K, V}, Acc) -> Acc + V end,
%%                              0, InnerTab),
%%         [OutVal * InnerSum | OuterAcc]
%%     end, [], OuterTab)
%%
%%   Each outer element multiplies its value by InnerSum (6):
%%     {3,30} -> 30*6 = 180, {2,20} -> 20*6 = 120, {1,10} -> 10*6 = 60
%%   Result (cons-prepend, ordered_set traversal order 1..3):
%%     [180, 120, 60]   (last cons-prepend = element 3 at head)
%%
%% OTP verification (OTP 29.0.5):
%%   erl -noshell -eval \
%%     "OT=ets:new(o,[ordered_set]),
%%      IT=ets:new(i,[ordered_set]),
%%      [ets:insert(OT,{K,V})||{K,V}<-[{1,10},{2,20},{3,30}]],
%%      [ets:insert(IT,{K,V})||{K,V}<-[{a,1},{b,2},{c,3}]],
%%      R=ets:foldl(
%%          fun({_,OV},OA)->
%%              IS=ets:foldl(fun({_,IV},IA)->IA+IV end,0,IT),
%%              [OV*IS|OA]
%%          end,[],OT),
%%      io:format(\"~p~n\",[R]),halt(0)."
%%   % [180,120,60]
%%
%% `foldr_receive_park/0` is the selected ETS foldr oracle. It walks an
%% ordered_set from key 3 to key 1 and parks once inside every callback.
%% Prepending each value therefore reconstructs ascending value order.
%%
%% OTP verification (OTP 29.0.5):
%%   erl -noshell -eval \
%%     "T=ets:new(t,[ordered_set]),
%%      [ets:insert(T,{K,V})||{K,V}<-[{1,10},{2,20},{3,30}]],
%%      R=ets:foldr(
%%          fun({_,V},A)->receive after 0->ok end,[V|A] end,[],T),
%%      io:format(\"~p~n\",[R]),halt(0)."
%%   % [10,20,30]
-module(nested_ho_bif_test).
-export([nested_foldl/0, foldr_receive_park/0]).

nested_foldl() ->
    OuterTab = ets:new(outer, [ordered_set]),
    InnerTab = ets:new(inner, [ordered_set]),
    lists:foreach(fun({K, V}) -> ets:insert(OuterTab, {K, V}) end,
                  [{1, 10}, {2, 20}, {3, 30}]),
    lists:foreach(fun({K, V}) -> ets:insert(InnerTab, {K, V}) end,
                  [{a, 1}, {b, 2}, {c, 3}]),
    Result = ets:foldl(
        fun({_Key, OutVal}, OuterAcc) ->
            InnerSum = ets:foldl(
                fun({_K, V}, Acc) -> Acc + V end,
                0,
                InnerTab),
            [OutVal * InnerSum | OuterAcc]
        end,
        [],
        OuterTab),
    ets:delete(OuterTab),
    ets:delete(InnerTab),
    Result.

foldr_receive_park() ->
    Tab = ets:new(foldr, [ordered_set]),
    lists:foreach(fun({K, V}) -> ets:insert(Tab, {K, V}) end,
                  [{1, 10}, {2, 20}, {3, 30}]),
    Result = ets:foldr(
        fun({_Key, Value}, Acc) ->
            receive after 0 -> ok end,
            [Value | Acc]
        end,
        [],
        Tab),
    ets:delete(Tab),
    Result.
