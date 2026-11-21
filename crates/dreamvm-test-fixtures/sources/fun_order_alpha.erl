%% Local funs of a module whose name sorts first, for fun term order
%% (dream_fun_term_order_diff): two lambdas, the second with a free variable.
-module(fun_order_alpha).
-export([constant/0, closing/1]).

constant() ->
    fun() -> alpha end.

closing(X) ->
    fun() -> X end.
