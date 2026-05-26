-module(compare).
-export([eq/2, neq/2, lt/2, gt/2, le/2, ge/2, exact_eq/2]).
eq(A, B) -> A == B.
neq(A, B) -> A /= B.
lt(A, B) -> A < B.
gt(A, B) -> A > B.
le(A, B) -> A =< B.
ge(A, B) -> A >= B.
exact_eq(A, B) -> A =:= B.
