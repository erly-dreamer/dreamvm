-module(comprehensions).
-export([squares/1, pairs/2]).

squares(L) -> [X*X || X <- L, X > 0].
pairs(L1, L2) -> [{A, B} || A <- L1, B <- L2, A =/= B].
