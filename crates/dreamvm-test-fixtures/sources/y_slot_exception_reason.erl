-module(y_slot_exception_reason).
-export([after_caught_deep/0]).

%% A Y-sourced badmatch must read the active frame, not stale storage left
%% above the frame top by a catch that unwound a deeper frame.

after_caught_deep() ->
    reason(fun() -> caught(bad) end).

caught(X) ->
    A = id(X),
    _ = try deep() catch _:_ -> ok end,
    {ok, _} = A.

deep() ->
    P = id(1),
    Q = id(2),
    R = id(3),
    _ = erlang:error({P, Q, R}),
    id(P).

reason(Fun) ->
    try Fun() of
        _ -> no_error
    catch
        error:Reason -> Reason
    end.

id(X) -> X.
