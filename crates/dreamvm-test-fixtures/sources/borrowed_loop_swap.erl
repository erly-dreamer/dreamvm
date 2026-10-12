%% Real BEAM coverage for carried arguments across a canonical CallExt.
%%
%% The old B becomes the next A, and the completed effect result becomes the
%% next B. Count is argument 2, so the source plan must preserve a carried
%% root and the distinct EffectResult generation across the boundary.
-module(borrowed_loop_swap).
-export([run/3, call_run/3]).

call_run(A, B, N) ->
    run(A, B, N).

run(A, _B, 0) -> A;
run(A, B, N) when is_integer(N), N > 0 ->
    run(B, A ++ [], N - 1).
