%% #54 receive-park regression pin: ets:foldl closure doing `receive after 0`.
%%
%% The closure calls `receive after 0`, which goes through the wait_timeout
%% machinery in BEAM bytecode.  Pre-#54 this would promote to
%% `apply_fun_interp_fault`; post-#54 the trap+resume substrate parks the
%% process on the timer, fires immediately, and the fold resumes.
%%
%% `fold_with_after_zero/0`:
%%   Five-item ETS set; ets:foldl with a closure that does
%%   `receive after 0 -> ok end` on every element (timeout branch fires
%%   immediately -- mailbox is empty).  Returns the accumulated list of
%%   second-element values in insertion order, demonstrating the fold
%%   completes correctly after five park+resume cycles.
%%
%% OTP verification (OTP 28.3):
%%   erl -noshell -eval \
%%     "T=ets:new(t,[ordered_set]),
%%      [ets:insert(T,{I,I*10})||I<-lists:seq(1,5)],
%%      R=ets:foldl(fun({_,V},A)->receive after 0->ok end,[V|A] end,[],T),
%%      io:format(\"~p~n\",[R]),halt(0)."
%%   % [50,40,30,20,10]
-module(ets_foldl_receive_park_test).
-export([fold_with_after_zero/0]).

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
