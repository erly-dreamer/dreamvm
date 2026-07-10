%% jit_error_tail: JIT recursion-admission W3b -- never-returning call-out.
%%
%% Each function's ONLY cross-module call is a cold `erlang:error/1` /
%% `erlang:nif_error/1` tail (a single-shot call-out that can only raise).
%% Before W3b the `call_ext erlang:error/1` blocked the whole body-recursive
%% function; W3b admits it (it lowers to a jump to the deopt/unwind block, so
%% the interpreter re-runs the faulting op and raises the exact OTP exception).
-module(jit_error_tail).
-export([sum_pos/1, prod/1, lc_double/1]).

%% Body-recursive with a never-returning `erlang:error(badarg)` tail on the
%% bad-element clause: the recursive `H + sum_pos(T)` stays native, and the
%% error clause no longer forces the whole function onto the interpreter.
sum_pos([]) ->
    0;
sum_pos([H | T]) when H > 0 ->
    H + sum_pos(T);
sum_pos(_) ->
    erlang:error(badarg).

%% Never-returning `erlang:nif_error/1` in the recursion BASE clause (the shape
%% an on_load-less NIF stub takes). prod/1 multiplies a list of integers; an
%% empty list is treated as a programming error.
prod([]) ->
    erlang:nif_error(empty_product);
prod([X]) ->
    X;
prod([H | T]) ->
    H * prod(T).

%% A real compiler-generated `-lc$`-style helper: the list comprehension lowers
%% to a self-recursive helper whose bad-generator clause tail-calls
%% `erlang:error({bad_generator, _})`. Exercises the exact shape the corpus
%% unlock targets end-to-end.
lc_double(L) ->
    [X * 2 || X <- L].
